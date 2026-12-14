// SPDX-License-Identifier: GPL-3.0-or-later
use crate::Snapshot;
use serde::Serialize;
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", content = "conversation", rename_all = "snake_case")]
pub enum DebugActor {
    #[default]
    Human,
    Agent(String),
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HandoffPhase {
    #[default]
    Ready,
    Draining,
    Blocked,
}

/// Who let an agent take or create a session: the engineer's click, or the
/// engineer's tool permission settings that allowed it without asking.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GrantedBy {
    #[default]
    Human,
    Settings,
}

impl GrantedBy {
    fn control_reason(self, cleanup_only: bool) -> &'static str {
        match (self, cleanup_only) {
            (Self::Human, false) => "Human granted control",
            (Self::Human, true) => "Human granted the creator control only to end this session",
            (Self::Settings, false) => "Allowed by tool permission settings",
            (Self::Settings, true) => {
                "Allowed by tool permission settings: the creator may only end this session"
            }
        }
    }

    fn creation_reason(self) -> &'static str {
        match self {
            Self::Human => "Session created",
            Self::Settings => "Session created; allowed by tool permission settings",
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct ControlRequest {
    pub id: u64,
    pub conversation: String,
    pub reason: String,
    pub cleanup_only: bool,
    #[serde(skip)]
    pub(crate) fence: ControlFence,
    #[serde(skip)]
    pub(crate) requested_at: std::time::Instant,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct SessionControl {
    pub creator: Option<DebugActor>,
    pub creator_available: bool,
    pub driver: DebugActor,
    pub generation: u64,
    pub revocation: u64,
    pub phase: HandoffPhase,
    pub pending: Option<ControlRequest>,
    pub granted_request: Option<u64>,
    pub last_agent: Option<String>,
    pub reason: Option<String>,
    pub interruption: Option<(u64, String)>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ControlFence {
    pub(crate) epoch: u64,
    pub(crate) generation: u64,
    pub(crate) revocation: u64,
    pub(crate) session: Option<String>,
    pub(crate) incarnation: Option<u64>,
    pub(crate) cores: Vec<bkpt_debug_model::CoreState>,
}

impl ControlFence {
    pub(crate) fn capture(snapshot: &Snapshot) -> Self {
        Self::from_parts(snapshot.session_epoch, &snapshot.control, snapshot.connection.as_ref())
    }

    pub(crate) fn from_parts(epoch: u64, control: &SessionControl, connection: Option<&bkpt_debug_model::Connection>) -> Self {
        Self {
            epoch,
            generation: control.generation,
            revocation: control.revocation,
            session: connection
                .map(|connection| connection.session_id().into()),
            incarnation: connection
                .map(|connection| connection.incarnation()),
            cores: connection
                .into_iter()
                .flat_map(|connection| connection.cores().values().cloned())
                .collect(),
        }
    }
}

impl SessionControl {
    pub fn driven_by(&self, conversation: &str) -> bool {
        self.driver == DebugActor::Agent(conversation.into())
    }
    pub fn owned_by(&self, conversation: &str) -> bool {
        self.driven_by(conversation) && self.phase == HandoffPhase::Ready
    }

    pub fn can_end(&self, actor: &DebugActor) -> Result<(), String> {
        if actor == &DebugActor::Human {
            return Ok(());
        }
        if self.creator.as_ref() != Some(actor) {
            return Err("An agent can only end a debug session it started".into());
        }
        if let DebugActor::Agent(conversation) = actor {
            if !self.creator_available || self.driver != DebugActor::Agent(conversation.clone()) {
                return Err("Request and receive control before ending this session".into());
            }
        }
        Ok(())
    }

    pub(crate) fn establish(&mut self, creator: DebugActor) {
        self.establish_by(creator, GrantedBy::Human);
    }

    pub(crate) fn establish_by(&mut self, creator: DebugActor, by: GrantedBy) {
        self.creator = Some(creator.clone());
        self.creator_available = true;
        self.pending = None;
        self.change_driver(creator, by.creation_reason());
    }

    pub(crate) fn request(
        &mut self,
        conversation: String,
        reason: String,
        fence: ControlFence,
    ) -> Result<ControlRequest, String> {
        if conversation.is_empty() || conversation.len() > 256 || reason.len() > 1024 {
            return Err("Invalid conversation identity or control request".into());
        }
        let cleanup_only = self.phase == HandoffPhase::Blocked
            && self.creator.as_ref() == Some(&DebugActor::Agent(conversation.clone()));
        if self.phase != HandoffPhase::Ready && !cleanup_only {
            return Err("busy: Wait for the current control handoff".into());
        }
        if let DebugActor::Agent(owner) = &self.driver {
            return Err(format!(
                "not_owner: Conversation {owner} already controls this session"
            ));
        }
        if let Some(pending) = &self.pending {
            if pending.requested_at.elapsed() < std::time::Duration::from_secs(90) {
                return if pending.conversation == conversation && pending.fence == fence {
                    Ok(pending.clone())
                } else {
                    Err("busy: Another control request is awaiting a decision".into())
                };
            }
        }
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let request = ControlRequest {
            id: NEXT.fetch_add(1, Ordering::Relaxed),
            conversation,
            reason,
            cleanup_only,
            fence,
            requested_at: std::time::Instant::now(),
        };
        self.pending = Some(request.clone());
        Ok(request)
    }

    #[cfg(test)]
    pub(crate) fn grant(&mut self, id: u64, current: &ControlFence) -> Result<String, String> {
        self.grant_by(id, current, GrantedBy::Human)
    }

    pub(crate) fn grant_by(&mut self, id: u64, current: &ControlFence, by: GrantedBy) -> Result<String, String> {
        let pending = self
            .pending
            .as_ref()
            .ok_or("stale_grant: No control request is pending")?;
        if pending.id != id {
            return Err("stale_grant: This is not the current control request".into());
        }
        if self.driver != DebugActor::Human
            || (self.phase != HandoffPhase::Ready
                && !(pending.cleanup_only && self.phase == HandoffPhase::Blocked))
            || &pending.fence != current
            || pending.requested_at.elapsed() >= std::time::Duration::from_secs(90)
        {
            self.pending = None;
            return Err("stale_grant: Debug context changed while approval was pending; request control again".into());
        }
        let conversation = pending.conversation.clone();
        let cleanup_only = pending.cleanup_only;
        self.pending = None;
        self.change_driver(
            DebugActor::Agent(conversation.clone()),
            by.control_reason(false),
        );
        self.granted_request = Some(id);
        if cleanup_only {
            self.phase = HandoffPhase::Blocked;
            self.reason = Some(by.control_reason(true).into());
        }
        Ok(conversation)
    }

    pub(crate) fn deny(&mut self, id: u64) {
        if self
            .pending
            .as_ref()
            .is_some_and(|request| request.id == id)
        {
            self.pending = None;
        }
    }

    pub(crate) fn conversation_closed(&mut self, conversation: &str) {
        if self.creator.as_ref() == Some(&DebugActor::Agent(conversation.into())) {
            self.creator_available = false;
        }
        if self
            .pending
            .as_ref()
            .is_some_and(|request| request.conversation == conversation)
        {
            self.pending = None;
        }
    }

    pub(crate) fn conversation_opened(&mut self, conversation: &str) {
        if self.creator.as_ref() == Some(&DebugActor::Agent(conversation.into())) {
            self.creator_available = true;
        }
    }

    pub(crate) fn revoke(&mut self, revocation: u64, reason: &str) {
        self.revoke_control(revocation, reason, true);
    }

    pub(crate) fn revoke_control(&mut self, revocation: u64, reason: &str, cancel_turn: bool) {
        self.revocation = revocation;
        if let DebugActor::Agent(conversation) = &self.driver {
            self.last_agent = Some(conversation.clone());
            if cancel_turn {
                let sequence = self
                    .interruption
                    .as_ref()
                    .map_or(1, |(sequence, _)| sequence.wrapping_add(1));
                self.interruption = Some((sequence, conversation.clone()));
            }
        }
        self.pending = None;
        self.change_driver(DebugActor::Human, reason);
        self.phase = HandoffPhase::Draining;
    }

    pub(crate) fn changed_by_human(&mut self) {
        self.generation = self.generation.wrapping_add(1);
    }

    fn change_driver(&mut self, driver: DebugActor, reason: &str) {
        if let DebugActor::Agent(conversation) = &driver {
            self.last_agent = Some(conversation.clone());
        }
        self.driver = driver;
        self.granted_request = None;
        self.generation = self.generation.wrapping_add(1);
        self.phase = HandoffPhase::Ready;
        self.reason = Some(reason.into());
    }

    pub(crate) fn clear(&mut self) {
        let generation = self.generation.wrapping_add(1);
        let revocation = self.revocation;
        let interruption = self.interruption.take();
        *self = Self {
            generation,
            revocation,
            interruption,
            ..Default::default()
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fence(control: &SessionControl) -> ControlFence {
        ControlFence {
            epoch: 1,
            generation: control.generation,
            revocation: control.revocation,
            session: Some("session".into()),
            incarnation: Some(1),
            cores: vec![],
        }
    }

    fn grant(control: &mut SessionControl, conversation: &str) {
        let current = fence(control);
        let request = control
            .request(conversation.into(), "Investigate".into(), current.clone())
            .unwrap();
        control.grant(request.id, &current).unwrap();
    }

    #[test]
    fn creator_and_driver_have_separate_rights_in_both_directions() {
        let mut control = SessionControl::default();
        control.establish(DebugActor::Human);
        grant(&mut control, "one");
        assert!(control.owned_by("one"));
        assert!(control.can_end(&DebugActor::Agent("one".into())).is_err());
        assert!(control.can_end(&DebugActor::Human).is_ok());
        control.establish(DebugActor::Agent("one".into()));
        assert!(control.can_end(&DebugActor::Human).is_ok());
        assert!(control.can_end(&DebugActor::Agent("two".into())).is_err());
        assert!(control.can_end(&DebugActor::Agent("one".into())).is_ok());
        control.revoke(1, "Human took control");
        control.phase = HandoffPhase::Ready;
        assert!(control.can_end(&DebugActor::Agent("one".into())).is_err());
        grant(&mut control, "one");
        assert!(control.can_end(&DebugActor::Agent("one".into())).is_ok());
    }

    #[test]
    fn takeover_invalidates_pending_grants_and_never_leaves_an_unowned_session() {
        let mut control = SessionControl::default();
        control.establish(DebugActor::Human);
        let before = fence(&control);
        let pending = control
            .request("one".into(), "Inspect".into(), before.clone())
            .unwrap();
        control.revoke(1, "Human took control during approval");
        assert_eq!(control.driver, DebugActor::Human);
        assert!(control.grant(pending.id, &before).is_err());
        assert!(!control.owned_by("one"));
        assert!(
            control
                .request("one".into(), "Inspect".into(), fence(&control))
                .is_err()
        );
    }

    #[test]
    fn pending_request_is_specific_idempotent_expiring_and_resolved_once() {
        let mut control = SessionControl::default();
        control.establish(DebugActor::Human);
        let current = fence(&control);
        assert!(control.grant(42, &current).is_err());
        let pending = control
            .request("one".into(), "Inspect".into(), current.clone())
            .unwrap();
        assert_eq!(
            pending.id,
            control
                .request("one".into(), "Inspect".into(), current.clone())
                .unwrap()
                .id
        );
        assert!(
            control
                .request("two".into(), "Inspect".into(), current.clone())
                .is_err()
        );
        assert!(control.grant(pending.id + 1, &current).is_err());
        control.grant(pending.id, &current).unwrap();
        assert!(control.grant(pending.id, &current).is_err());
        control.revoke(1, "Released");
        control.phase = HandoffPhase::Ready;
        let current = fence(&control);
        let pending = control
            .request("one".into(), "Inspect".into(), current.clone())
            .unwrap();
        control.pending.as_mut().unwrap().requested_at -= std::time::Duration::from_secs(91);
        assert!(control.grant(pending.id, &current).is_err());
        assert_eq!(control.driver, DebugActor::Human);
    }

    #[test]
    fn a_grant_or_session_allowed_by_settings_says_so_instead_of_naming_a_human() {
        let mut control = SessionControl::default();
        control.establish(DebugActor::Human);
        let current = fence(&control);
        let request = control
            .request("one".into(), "Investigate".into(), current.clone())
            .unwrap();
        control.grant_by(request.id, &current, GrantedBy::Settings).unwrap();
        assert!(control.owned_by("one"));
        assert_eq!(control.reason.as_deref(), Some("Allowed by tool permission settings"));

        control.revoke(1, "Human took control");
        control.phase = HandoffPhase::Ready;
        let current = fence(&control);
        let request = control
            .request("one".into(), "Investigate".into(), current.clone())
            .unwrap();
        control.grant(request.id, &current).unwrap();
        assert_eq!(control.reason.as_deref(), Some("Human granted control"));

        control.establish_by(DebugActor::Agent("one".into()), GrantedBy::Settings);
        assert_eq!(
            control.reason.as_deref(),
            Some("Session created; allowed by tool permission settings")
        );
        control.establish(DebugActor::Agent("one".into()));
        assert_eq!(control.reason.as_deref(), Some("Session created"));
    }

    #[test]
    fn closing_creator_cancels_requests_and_reopening_does_not_restore_control() {
        let mut control = SessionControl::default();
        control.establish(DebugActor::Agent("one".into()));
        control.revoke(1, "Human took control");
        control.phase = HandoffPhase::Ready;
        control
            .request("one".into(), "Resume".into(), fence(&control))
            .unwrap();
        control.conversation_closed("one");
        assert!(!control.creator_available);
        assert!(control.pending.is_none());
        assert!(control.can_end(&DebugActor::Human).is_ok());
        control.conversation_opened("one");
        assert!(control.creator_available);
        assert!(!control.owned_by("one"));
        grant(&mut control, "one");
        assert!(control.can_end(&DebugActor::Agent("one".into())).is_ok());
    }
}
