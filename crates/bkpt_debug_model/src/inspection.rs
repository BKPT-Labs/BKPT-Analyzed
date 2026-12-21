// SPDX-License-Identifier: GPL-3.0-or-later
use crate::{config::*, DebugSession, InspectionData, RunState};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct PanelId(pub u64);
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct RequestId(pub u64);

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Selection {
    pub core_role: CoreRole,
    pub image_id: Option<ImageId>,
    pub frame: u32,
    pub saved_context: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct InspectionContext {
    pub incarnation: u64,
    pub session_id: String,
    pub endpoint: String,
    pub selection: Selection,
    pub state_revision: u64,
    pub stop_id: u64,
    pub source_revision: u64,
    pub artifacts: BTreeMap<ImageId, String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InspectionQuery {
    Locals,
    Globals(String),
    ValueInfo(String),
    Formatted { expression: String, format: String },
    Expression(String),
    Children(String),
    ChildrenPage { expression: String, from: u32 },
    Stack,
    Registers,
    SystemRegisters,
    Disassembly,
    MemoryExpression { expression: String, length: u32, allow_side_effects: bool },
    Memory {
        address: u64,
        length: u32,
        allow_side_effects: bool,
    },
    Breakpoints,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InspectionRequest {
    pub id: RequestId,
    pub panel: PanelId,
    pub generation: u64,
    pub context: InspectionContext,
    pub query: InspectionQuery,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    Inspect(Box<InspectionRequest>),
    /// Abandon the read's delivery; never interrupt or resume the target.
    CancelRead(RequestId),
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct VariablePresentation {
    pub role: String,
    pub availability: String,
    pub provenance: String,
    pub display_value: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub type_provenance: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview: Option<VariablePreview>,
}
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct VariablePreview {
    pub fields: Vec<Variable>,
    pub reported: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Variable {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub presentation: Option<Box<VariablePresentation>>,
    pub name: String,
    pub expression: Option<String>,
    pub value: String,
    pub type_name: Option<String>,
    pub argument: bool,
    pub child_expression: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Expansion {
    pub context: InspectionContext,
    pub expression: String,
    pub page_from: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub enum PanelStatus {
    Unavailable(String),
    Pending,
    Ready {
        context: InspectionContext,
        data: InspectionData,
    },
    Failed(String),
}

#[derive(Clone, Debug)]
pub struct PanelState {
    pub(crate) selection: Selection,
    pub(crate) generation: u64,
    pub(crate) pending: Option<InspectionRequest>,
    pub(crate) status: PanelStatus,
}

impl PanelState {
    /// An offline provider supplies the same presentation state without a pending
    /// request or an effect that could reach a debugger transport.
    pub fn observed(selection: Selection, status: PanelStatus) -> Self {
        Self { selection, generation: 0, pending: None, status }
    }
    pub fn selection(&self) -> &Selection {
        &self.selection
    }
    pub fn status(&self) -> &PanelStatus {
        &self.status
    }
    pub fn expansion(&self, row: usize) -> Option<Expansion> {
        let PanelStatus::Ready {
            context,
            data: InspectionData::Variables(variables),
        } = &self.status
        else {
            return None;
        };
        Some(Expansion {
            context: context.clone(),
            expression: variables.get(row)?.child_expression.clone()?,
            page_from: None,
        })
    }
}

/// An adapter must populate this from the actual reply envelope and effective
/// frame/source result. Copying the request's expected revisions defeats fencing.
#[derive(Clone, Debug)]
pub struct InspectionReply {
    pub request: RequestId,
    pub context: InspectionContext,
    pub result: Result<InspectionData, String>,
}

impl DebugSession {
    pub fn pin(&mut self, panel: PanelId, selection: Selection) -> Result<Vec<Effect>, String> {
        let core = self
            .config
            .core(&selection.core_role)
            .ok_or("Unknown core role")?;
        if selection.frame > 127
            || selection
                .image_id
                .as_ref()
                .is_some_and(|id| !core.images.iter().any(|image| &image.id == id))
            || selection
                .saved_context
                .as_ref()
                .is_some_and(|id| !valid_text(id))
        {
            return Err("Invalid frame, image or saved context".into());
        }
        if !self.panels.contains_key(&panel) && self.panels.len() >= 128 {
            return Err("Too many inspection panels".into());
        }
        let generation = self.panels.get(&panel).map_or(Ok(1), |p| {
            p.generation
                .checked_add(1)
                .ok_or("Panel generation exhausted")
        })?;
        let previous = self.panels.insert(
            panel,
            PanelState {
                selection,
                generation,
                pending: None,
                status: PanelStatus::Unavailable("Inspection needs a fresh read".into()),
            },
        );
        Ok(previous
            .and_then(|p| p.pending)
            .map(|request| vec![Effect::CancelRead(request.id)])
            .unwrap_or_default())
    }

    pub fn close_panel(&mut self, panel: PanelId) -> Vec<Effect> {
        self.panels
            .remove(&panel)
            .and_then(|p| p.pending)
            .map(|r| vec![Effect::CancelRead(r.id)])
            .unwrap_or_default()
    }

    pub fn cancel(&mut self, panel: PanelId) -> Vec<Effect> {
        let Some(panel) = self.panels.get_mut(&panel) else {
            return vec![];
        };
        panel.status = PanelStatus::Unavailable("Inspection cancelled".into());
        panel
            .pending
            .take()
            .map(|r| vec![Effect::CancelRead(r.id)])
            .unwrap_or_default()
    }

    fn inspection_context(
        &self,
        selection: &Selection,
        query: &InspectionQuery,
    ) -> Result<InspectionContext, String> {
        let connection = self.connection.as_ref().ok_or("Disconnected")?;
        if !connection.synchronized {
            return Err("Debug events need resynchronization".into());
        }
        let core = connection
            .cores
            .get(&selection.core_role)
            .ok_or("Core is not bound")?;
        if core.state != RunState::Halted && !matches!(query, InspectionQuery::Breakpoints) {
            return Err("Inspection requires this core to be halted".into());
        }
        if matches!(
            query,
            InspectionQuery::Locals | InspectionQuery::ValueInfo(_) | InspectionQuery::Formatted { .. } | InspectionQuery::Expression(_) | InspectionQuery::Children(_) | InspectionQuery::ChildrenPage { .. }
        ) && !core.capabilities.explicit_frames
        {
            return Err("Toolkit does not advertise frame-safe inspection".into());
        }
        if selection.saved_context.is_some() && !core.capabilities.saved_contexts {
            return Err("Saved-context inspection is unavailable".into());
        }
        Ok(InspectionContext {
            incarnation: connection.incarnation,
            session_id: connection.session_id.clone(),
            endpoint: core.endpoint.clone(),
            selection: selection.clone(),
            state_revision: core.state_revision,
            stop_id: core.stop_id,
            source_revision: core.source_revision,
            artifacts: core.artifacts.clone(),
        })
    }

    pub fn inspect(
        &mut self,
        panel: PanelId,
        query: InspectionQuery,
    ) -> Result<Vec<Effect>, String> {
        let state = self.panels.get(&panel).ok_or("Unknown inspection panel")?;
        let context = self.inspection_context(&state.selection, &query)?;
        let capabilities = &self.connection.as_ref().expect("context checked").cores
            [&state.selection.core_role]
            .capabilities;
        let supported = match &query {
            InspectionQuery::Globals(text) => capabilities.expressions && text.len() <= 128,
            InspectionQuery::ValueInfo(text) => capabilities.expressions && valid_text(text),
            InspectionQuery::Formatted { expression, format } => capabilities.expressions && valid_text(expression)
                && ["natural", "hexadecimal", "decimal", "binary", "octal"].contains(&format.as_str()),
            InspectionQuery::Locals => capabilities.locals,
            InspectionQuery::Expression(text) => capabilities.expressions && valid_text(text),
            InspectionQuery::Children(text) => capabilities.children && valid_text(text),
            InspectionQuery::ChildrenPage { expression, from } => capabilities.children && valid_text(expression) && from.checked_add(32).is_some(),
            InspectionQuery::Stack => capabilities.stack,
            InspectionQuery::SystemRegisters => capabilities.registers
                && state.selection.saved_context.is_none(),
            InspectionQuery::Registers => capabilities.registers && state.selection.frame == 0,
            InspectionQuery::Disassembly => capabilities.disassembly && capabilities.stack,
            InspectionQuery::MemoryExpression { expression, length, .. } => capabilities.memory && valid_text(expression) && (1..=4096).contains(length),
            InspectionQuery::Memory { length, .. } => {
                capabilities.memory && (1..=4096).contains(length)
            }
            InspectionQuery::Breakpoints => capabilities.breakpoints,
        };
        if !supported {
            return Err("Inspection query is invalid or unsupported".into());
        }
        self.next_request = self
            .next_request
            .checked_add(1)
            .ok_or("Request identity exhausted")?;
        let request = InspectionRequest {
            id: RequestId(self.next_request),
            panel,
            generation: state.generation,
            context,
            query,
        };
        let state = self.panels.get_mut(&panel).expect("checked panel");
        let mut effects = vec![];
        if let Some(prior) = state.pending.replace(request.clone()) {
            effects.push(Effect::CancelRead(prior.id));
        }
        state.status = PanelStatus::Pending;
        effects.push(Effect::Inspect(Box::new(request)));
        Ok(effects)
    }

    pub fn expand(&mut self, panel: PanelId, expansion: Expansion) -> Result<Vec<Effect>, String> {
        let selection = &self
            .panels
            .get(&panel)
            .ok_or("Unknown inspection panel")?
            .selection;
        let query = match expansion.page_from {
            Some(from) => InspectionQuery::ChildrenPage { expression: expansion.expression, from },
            None => InspectionQuery::Children(expansion.expression),
        };
        if self.inspection_context(selection, &query)? != expansion.context
        {
            return Err("Variable expansion belongs to an obsolete context".into());
        }
        self.inspect(panel, query)
    }

    /// Returns false for obsolete/mismatched replies; never repaints another panel.
    pub fn complete(&mut self, reply: InspectionReply) -> bool {
        let Some(request) = self
            .panels
            .values()
            .filter_map(|p| p.pending.as_ref())
            .find(|r| r.id == reply.request)
            .cloned()
        else {
            return false;
        };
        let valid = request.context == reply.context
            && self
                .inspection_context(&request.context.selection, &request.query)
                .is_ok_and(|current| current == reply.context)
            && self.panels[&request.panel].generation == request.generation;
        let panel = self
            .panels
            .get_mut(&request.panel)
            .expect("request owns panel");
        panel.pending = None;
        if !valid {
            panel.status =
                PanelStatus::Unavailable("Inspection reply context did not match".into());
            return false;
        }
        panel.status = match reply.result {
            Ok(data) if data.bounded() => PanelStatus::Ready {
                context: reply.context,
                data,
            },
            Ok(_) => PanelStatus::Failed("Inspection reply exceeded the display bounds".into()),
            Err(reason) => PanelStatus::Failed(reason.chars().take(4096).collect()),
        };
        true
    }

    /// Failed envelopes lack success context. Complete only the still-pending ID;
    /// never fabricate effective frame/revision metadata from the request.
    pub fn fail_read(&mut self, id: RequestId, reason: String) -> bool {
        let Some(panel) = self
            .panels
            .values_mut()
            .find(|p| p.pending.as_ref().is_some_and(|r| r.id == id))
        else {
            return false;
        };
        panel.pending = None;
        panel.status = PanelStatus::Failed(reason.chars().take(4096).collect());
        true
    }
}
