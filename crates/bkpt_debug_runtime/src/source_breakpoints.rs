// SPDX-License-Identifier: GPL-3.0-or-later
//! Source requests retain the exact core, image build and source revision.
use bkpt_debug_model::{
    config::{CoreRole, ImageId},
    Breakpoint, Connection, SourceLocation,
};

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct SourceContext {
    pub session: String,
    pub incarnation: u64,
    pub role: CoreRole,
    pub endpoint: String,
    pub source_revision: u64,
    pub image: String,
    pub artifact: String,
}
impl SourceContext {
    pub fn capture(connection: &Connection, role: &CoreRole, image: &str) -> Option<Self> {
        if !connection.synchronized() {
            return None;
        }
        let core = connection.cores().get(role)?;
        Some(Self {
            session: connection.session_id().into(),
            incarnation: connection.incarnation(),
            role: role.clone(),
            endpoint: core.endpoint.clone(),
            source_revision: core.source_revision,
            image: image.into(),
            artifact: core.artifacts.get(&ImageId(image.into()))?.clone(),
        })
    }
    pub fn matches(&self, connection: Option<&Connection>) -> bool {
        connection
            .and_then(|c| Self::capture(c, &self.role, &self.image))
            .as_ref()
            == Some(self)
    }
}
#[derive(Clone, Debug, serde::Serialize)]
pub enum SourceBreakpointAction {
    Add { condition: Option<String> },
    Remove { number: String },
}
#[derive(Clone, Debug, serde::Serialize)]
pub struct SourceBreakpointRequest {
    pub ticket: u64,
    pub saved_id: Option<String>,
    pub context: SourceContext,
    pub source: SourceLocation,
    pub action: SourceBreakpointAction,
}
#[derive(Clone, Debug, serde::Serialize)]
pub enum SourceBreakpointOutcome {
    Pending(SourceBreakpointRequest),
    Rejected {
        request: SourceBreakpointRequest,
        reason: String,
    },
    Unknown {
        request: SourceBreakpointRequest,
        reason: String,
    },
}

/// Engine-confirmed ownership outlives rows hidden by a failed or stale list.
#[derive(Clone, Debug)]
pub struct SourceBreakpointBinding {
    pub(crate) context: SourceContext,
    pub(crate) point: Breakpoint,
    pub(crate) source_ticket: Option<u64>,
}
impl SourceBreakpointBinding {
    pub(crate) fn matches(&self, point: &Breakpoint) -> bool {
        if self.point.number != point.number {
            return false;
        }
        fn address(point: &Breakpoint) -> Option<u64> {
            let value = point.address.as_deref()?;
            let digits = value
                .strip_prefix("0x")
                .or_else(|| value.strip_prefix("0X"))?;
            u64::from_str_radix(digits, 16).ok()
        }
        match (address(&self.point), address(point)) {
            (Some(owned), Some(listed)) => owned == listed,
            // Without an engine image identity, a newly resolved address cannot
            // prove that a pending location resolved into the originally chosen ELF.
            (None, None) => {
                self.point.pending
                    && point.pending
                    && !self.point.location.is_empty()
                    && self.point.location == point.location
            }
            _ => false,
        }
    }
}
#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct SourceBreakpoints {
    /// Invalidates lists started before a mutation or a selection change.
    #[serde(skip)]
    pub read_ticket: u64,
    #[serde(skip)]
    pub cancel_after_add: Option<u64>,
    /// Only confirmed adds establish ownership; each binding freezes its image build.
    #[serde(skip)]
    pub bindings: std::collections::BTreeMap<String, SourceBreakpointBinding>,
    pub context: Option<SourceContext>,
    pub points: Vec<Breakpoint>,
    pub pending_read: bool,
    pub error: Option<String>,
    pub outcome: Option<SourceBreakpointOutcome>,
    pub revision: u64,
}

/// Outcome of a persisted source intent installed before launch or while attached.
/// The private handle belongs only to this exact session and image build.
#[derive(Clone, Debug, serde::Serialize)]
pub struct SavedBreakpointResult {
    pub id: String,
    pub context: SourceContext,
    pub requested: SourceLocation,
    pub point: Option<Breakpoint>,
    pub error: Option<String>,
}

impl SourceBreakpoints {
    pub(crate) fn remember(&mut self, context: SourceContext, point: Breakpoint, source_ticket: Option<u64>) {
        self.points.retain(|existing| existing.number != point.number);
        self.bindings.insert(point.number.clone(), SourceBreakpointBinding {
            context,
            point: point.clone(),
            source_ticket,
        });
        self.points.push(point);
    }

    pub fn confirmed_image<'a>(&'a self, connection: Option<&Connection>, point: &Breakpoint) -> Option<&'a str> {
        self.bindings.get(&point.number)
            .filter(|binding| binding.context.matches(connection) && binding.matches(point))
            .map(|binding| binding.context.image.as_str())
    }

    pub fn confirmed_point(&self, context: &SourceContext, number: &str) -> Option<&Breakpoint> {
        let binding = self.bindings.get(number).filter(|b| &b.context == context)?;
        self.points.iter().find(|p| p.number == number && binding.matches(p))
            .or(Some(&binding.point))
    }
}
