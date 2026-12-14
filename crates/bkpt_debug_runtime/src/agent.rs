// SPDX-License-Identifier: GPL-3.0-or-later
//! Trusted in-process agent admission. The editor supplies conversation identity.
use crate::{Command, Runtime};
use bkpt_debug_model::config::CoreRole;
use tokio::sync::{oneshot, watch};

#[derive(Clone, Debug, Default)]
pub struct ControlRevocation {
    pub generation: u64,
    pub epoch: u64,
    pub conversation: Option<String>,
    pub affected_conversation: Option<String>,
    pub cancel_turn: bool,
    pub reason: String,
    pub(crate) pause_roles: std::collections::BTreeSet<CoreRole>,
    pub(crate) pause_all: bool,
}

pub enum ControlCommand {
    Request {
        conversation: String,
        reason: String,
        fence: crate::ControlFence,
        reply: oneshot::Sender<Result<crate::ControlRequest, String>>,
    },
    Grant { id: u64, by: crate::GrantedBy, reply: oneshot::Sender<Result<(), String>> },
    Deny(u64),
    Conversation { conversation: String, available: bool },
}

pub struct AgentAttach {
    pub(crate) conversation: String,
    pub(crate) fence: crate::ControlFence,
    pub(crate) setup: std::sync::Arc<crate::config::Setup>,
    pub(crate) launch: Option<crate::config::Setup>,
    pub(crate) record: Option<bool>,
    pub(crate) available: bool,
    pub(crate) allowed_by: crate::GrantedBy,
    pub(crate) reply: oneshot::Sender<Result<serde_json::Value, String>>,
}
pub struct AgentEnd {
    pub(crate) conversation: String,
    pub(crate) fence: crate::ControlFence,
    pub(crate) reply: oneshot::Sender<Result<crate::CleanupReport, String>>,
}

impl Runtime {
    pub fn agent_attach_at(&self, conversation: String, record: Option<bool>, allowed_by: crate::GrantedBy, approved: &crate::Snapshot)
        -> Result<oneshot::Receiver<Result<serde_json::Value, String>>, String> {
        self.agent_open_at(conversation, record, allowed_by, approved, None)
    }

    pub fn agent_open_at(&self, conversation: String, record: Option<bool>, allowed_by: crate::GrantedBy, approved: &crate::Snapshot,
        launch: Option<crate::config::Setup>) -> Result<oneshot::Receiver<Result<serde_json::Value, String>>, String> {
        let setup = approved.configuration.clone().ok_or("Configure a target in BKPT views first")?;
        let (reply, result) = oneshot::channel();
        self.send(Command::AgentAttach(AgentAttach { conversation, fence: crate::ControlFence::capture(approved), setup, launch, record, available: true, allowed_by, reply }))?;
        Ok(result)
    }
    pub fn agent_end_at(&self, conversation: String, approved: &crate::Snapshot)
        -> Result<oneshot::Receiver<Result<crate::CleanupReport, String>>, String> {
        approved.control.can_end(&crate::DebugActor::Agent(conversation.clone()))?;
        let (reply, result) = oneshot::channel();
        self.send(Command::AgentEnd(AgentEnd { conversation, fence: crate::ControlFence::capture(approved), reply }))?;
        Ok(result)
    }
    pub fn control_changes(&self) -> watch::Receiver<ControlRevocation> {
        self.revocations.subscribe()
    }

    pub fn take_control(&self, reason: &str) {
        self.revoke_agent(None, reason, None, false);
    }

    pub(crate) fn revoke_agent(&self, conversation: Option<String>, reason: &str, pause: Option<CoreRole>, pause_all: bool) {
        self.revoke_observed(&self.snapshots.borrow(), conversation, reason, pause, pause_all);
    }

    fn revoke_observed(&self, snapshot: &crate::Snapshot, conversation: Option<String>, reason: &str,
        pause: Option<CoreRole>, pause_all: bool) -> Option<u64> {
        let epoch = snapshot.session_epoch;
        if conversation.as_ref().is_some_and(|conversation|
            !snapshot.control.driven_by(conversation)
                && snapshot.control.pending.as_ref().is_none_or(|request| &request.conversation != conversation)) {
            return None;
        }
        let affected = match &snapshot.control.driver {
            crate::DebugActor::Agent(conversation) => Some(conversation.clone()),
            crate::DebugActor::Human => snapshot.control.pending.as_ref().map(|request| request.conversation.clone()),
        };
        let mut generation = None;
        self.revocations.send_if_modified(|revocation| {
            let coalesced = revocation.epoch == epoch && revocation.generation != snapshot.control.revocation;
            if coalesced && conversation.is_some() { return false; }
            if !coalesced { revocation.pause_roles.clear(); revocation.pause_all = false; revocation.cancel_turn = false; }
            revocation.cancel_turn |= conversation.is_none();
            revocation.generation = revocation.generation.wrapping_add(1);
            generation = Some(revocation.generation);
            revocation.epoch = epoch;
            if !coalesced || revocation.conversation.is_some() { revocation.conversation = conversation; }
            revocation.affected_conversation = affected;
            revocation.reason = reason.into();
            if let Some(role) = pause { revocation.pause_roles.insert(role); }
            revocation.pause_all |= pause_all;
            true
        });
        generation
    }

    pub fn request_agent_control_at(&self, conversation: String, reason: String, approved: &crate::Snapshot)
        -> Result<oneshot::Receiver<Result<crate::ControlRequest, String>>, String> {
        if self.revocations.borrow().generation != approved.control.revocation {
            return Err("stale_grant: Control changed; read the current session before requesting".into());
        }
        let (reply, receiver) = oneshot::channel();
        self.send(Command::Control(ControlCommand::Request {
            conversation, reason, fence: crate::ControlFence::capture(approved), reply,
        }))?;
        Ok(receiver)
    }

    pub fn grant_agent_control(&self, request_id: u64) -> Result<oneshot::Receiver<Result<(), String>>, String> {
        self.grant_agent_control_by(request_id, crate::GrantedBy::Human)
    }

    pub fn grant_agent_control_by(&self, request_id: u64, by: crate::GrantedBy) -> Result<oneshot::Receiver<Result<(), String>>, String> {
        let (reply, receiver) = oneshot::channel();
        self.send(Command::Control(ControlCommand::Grant { id: request_id, by, reply }))?;
        Ok(receiver)
    }

    pub fn deny_agent_control(&self, request_id: u64) -> Result<(), String> {
        let snapshot = self.snapshots.borrow();
        if snapshot.control.granted_request == Some(request_id) {
            drop(snapshot);
            self.revoke_agent(None, "Control request denied or cancelled", None, false);
            return Ok(());
        }
        self.send(Command::Control(ControlCommand::Deny(request_id)))
    }

    pub fn agent_conversation(&self, conversation: String, available: bool) -> Result<(), String> {
        if !available {
            if self.snapshots.borrow().control.pending.as_ref().is_some_and(|request| request.conversation == conversation) {
                self.revoke_agent(Some(conversation.clone()), "Requesting conversation closed", None, false);
            } else { self.release_agent(conversation.clone())?; }
        }
        self.send(Command::Control(ControlCommand::Conversation { conversation, available }))
    }

    /// A closing conversation relinquishes only its own binding. No owner close.
    pub fn release_agent(&self, conversation: String) -> Result<(), String> {
        let _ = self.begin_agent_release(conversation);
        Ok(())
    }

    fn begin_agent_release(&self, conversation: String) -> Result<(u64, u64), &'static str> {
        let snapshot = self.snapshots.borrow();
        if !snapshot.control.driven_by(&conversation) {
            return Err("not_owner: This conversation does not control the current session");
        }
        let generation = self.revoke_observed(&snapshot, Some(conversation), "Agent released control", None, false)
            .ok_or("context_changed: Another control handoff is already pending. Read status")?;
        Ok((snapshot.session_epoch, generation))
    }

    /// Return the observed session only after the worker has drained this release.
    pub async fn release_agent_confirmed(&self, conversation: String) -> Result<crate::Snapshot, String> {
        let mut snapshots = self.snapshots();
        let (epoch, generation) = self.begin_agent_release(conversation)?;
        loop {
            {
                let snapshot = snapshots.borrow_and_update();
                if snapshot.session_epoch != epoch || self.revocations.borrow().generation != generation {
                    return Err("context_changed: Session or control changed during release. Read status".into());
                }
                if snapshot.control.revocation == generation {
                    if snapshot.control.driver != crate::DebugActor::Human || snapshot.connection.is_none() {
                        return Err("context_changed: Session or control changed during release. Read status".into());
                    }
                    match snapshot.control.phase {
                        crate::HandoffPhase::Ready | crate::HandoffPhase::Blocked => return Ok(snapshot.agent_view()),
                        crate::HandoffPhase::Draining => {}
                    }
                }
            }
            snapshots.changed().await.map_err(|_| "Debugger closed during control handoff")?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn confirmed_release_waits_for_its_own_completed_handoff() {
        for outcome in ["ready", "blocked", "human-first", "human-second", "disconnected"] {
            let mut snapshot = crate::tests::state().await.snapshot();
            snapshot.control.establish(crate::DebugActor::Agent("one".into()));
            let (updates, snapshots) = watch::channel(snapshot.clone());
            let (revocations, mut changes) = watch::channel(ControlRevocation::default());
            let (commands, _commands) = tokio::sync::mpsc::channel(1);
            let (stop, _stop) = watch::channel(false);
            let (_done, finished) = watch::channel(None);
            let runtime = Runtime { commands, stop, revocations, snapshots, finished,
                completion: Default::default() };
            if outcome == "human-first" {
                runtime.take_control("Human took control");
                let generation = changes.borrow().generation;
                assert!(runtime.release_agent_confirmed("one".into()).await.unwrap_err().starts_with("context_changed"));
                assert_eq!(changes.borrow().generation, generation);
                assert_eq!(changes.borrow().reason, "Human took control");
                continue;
            }
            let advance = async {
                changes.changed().await.unwrap();
                let generation = changes.borrow().generation;
                snapshot.control.revoke_control(generation, "Agent released control", false);
                updates.send_replace(snapshot.clone());
                tokio::task::yield_now().await;
                match outcome {
                    "ready" => snapshot.control.phase = crate::HandoffPhase::Ready,
                    "blocked" => {
                        snapshot.control.phase = crate::HandoffPhase::Blocked;
                        snapshot.control.reason = Some("unconfirmed core".into());
                    }
                    "human-second" => runtime.take_control("Human took control"),
                    "disconnected" => snapshot.session_epoch += 1,
                    _ => unreachable!(),
                }
                updates.send_replace(snapshot);
            };
            let (result, ()) = tokio::join!(runtime.release_agent_confirmed("one".into()), advance);
            match outcome {
                "ready" => {
                    let observed = result.unwrap();
                    assert_eq!(observed.control.phase, crate::HandoffPhase::Ready);
                    assert_eq!(observed.control.driver, crate::DebugActor::Human);
                    assert_eq!(observed.connection.unwrap().cores().len(), 2);
                }
                "blocked" => {
                    let observed = result.unwrap();
                    assert_eq!(observed.control.driver, crate::DebugActor::Human);
                    assert_eq!(observed.control.phase, crate::HandoffPhase::Blocked);
                    assert_eq!(observed.control.reason.as_deref(), Some("unconfirmed core"));
                }
                _ => assert!(result.unwrap_err().starts_with("context_changed")),
            }
        }
    }

    #[test]
    fn takeover_signal_does_not_depend_on_space_in_the_command_queue() {
        let (commands, mut receiver) = tokio::sync::mpsc::channel(1);
        let (stop, _stop_receiver) = watch::channel(false);
        let (_snapshots, snapshots) = watch::channel(crate::Snapshot::default());
        let (_finished, finished) = watch::channel(None);
        let (revocations, changes) = watch::channel(ControlRevocation::default());
        let runtime = Runtime {
            commands, stop, revocations, snapshots, finished,
            completion: std::sync::Arc::new((std::sync::Mutex::new(None), std::sync::Condvar::new())),
        };
        runtime.send(Command::ClearEvents).unwrap();
        assert!(runtime.send(Command::ClearPcProfiles).is_err());
        runtime.take_control("Human took control");
        assert_eq!(changes.borrow().generation, 1);
        assert_eq!(changes.borrow().reason, "Human took control");
        runtime.revoke_agent(None, "Pause first", Some("one".into()), false);
        runtime.revoke_agent(None, "Pause second", Some("two".into()), false);
        runtime.revoke_agent(Some("late-release".into()), "Late release", None, false);
        assert_eq!(changes.borrow().pause_roles.len(), 2);
        assert!(changes.borrow().conversation.is_none());
        assert!(matches!(receiver.try_recv().unwrap().1, Command::ClearEvents));
    }
}
