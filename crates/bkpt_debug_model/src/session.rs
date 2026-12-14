// SPDX-License-Identifier: GPL-3.0-or-later
use crate::{config::*, Effect, PanelId, PanelState, RequestId};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunState {
    Running,
    Halted,
    Unknown,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InspectionCapabilities {
    pub explicit_frames: bool,
    pub saved_contexts: bool,
    pub locals: bool,
    pub expressions: bool,
    pub children: bool,
    pub stack: bool,
    pub registers: bool,
    pub disassembly: bool,
    pub memory: bool,
    pub breakpoints: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CoreState {
    pub role: CoreRole,
    pub endpoint: String,
    pub state: RunState,
    pub state_revision: u64,
    pub stop_id: u64,
    pub source_revision: u64,
    /// Exact artifact identities, not filenames or modification times.
    pub artifacts: BTreeMap<ImageId, String>,
    pub capabilities: InspectionCapabilities,
}

#[derive(Clone, Debug)]
pub struct Connection {
    pub(crate) incarnation: u64,
    pub(crate) session_id: String,
    pub(crate) sequence: u64,
    pub(crate) synchronized: bool,
    pub(crate) cores: BTreeMap<CoreRole, CoreState>,
}

impl Connection {
    pub fn session_id(&self) -> &str {
        &self.session_id
    }
    pub fn sequence(&self) -> u64 {
        self.sequence
    }
    pub fn incarnation(&self) -> u64 {
        self.incarnation
    }
    pub fn synchronized(&self) -> bool {
        self.synchronized
    }
    pub fn cores(&self) -> &BTreeMap<CoreRole, CoreState> {
        &self.cores
    }
}

/// One owner per debugger workspace; contains no tasks, clocks, GPUI or I/O.
pub struct DebugSession {
    pub(crate) config: SessionConfig,
    pub(crate) connection: Option<Connection>,
    pub(crate) panels: BTreeMap<PanelId, PanelState>,
    pub(crate) next_request: u64,
    next_incarnation: u64,
}

impl DebugSession {
    pub fn new(config: SessionConfig) -> Result<Self, String> {
        config.validate()?;
        Ok(Self {
            config,
            connection: None,
            panels: BTreeMap::new(),
            next_request: 0,
            next_incarnation: 0,
        })
    }

    pub fn config(&self) -> &SessionConfig {
        &self.config
    }
    pub fn reconfigure(&mut self, config: SessionConfig) -> Result<(), String> {
        if self.connection.is_some() {
            return Err("Disconnect before changing session configuration".into());
        }
        config.validate()?;
        self.config = config;
        self.panels.clear();
        // Retained rows and in-flight reads can outlive discovery. Their local
        // identities must not repeat even if a new backend reuses wire IDs.
        Ok(())
    }
    pub fn connection(&self) -> Option<&Connection> {
        self.connection.as_ref()
    }
    pub fn panel(&self, id: PanelId) -> Option<&PanelState> {
        self.panels.get(&id)
    }
    pub fn panels(&self) -> &BTreeMap<PanelId, PanelState> {
        &self.panels
    }

    /// A submitted execution command makes previous inspection values obsolete
    /// immediately; the observed run state still comes only from Toolkit.
    pub fn invalidate_reads(&mut self, role: Option<&CoreRole>, reason: &str) -> Vec<Effect> {
        self.invalidate(role, reason)
    }

    /// The client supplies a complete snapshot after negotiating capabilities.
    /// Reconnect always changes the local incarnation, even if wire IDs repeat.
    pub fn connect(
        &mut self,
        session_id: String,
        sequence: u64,
        cores: Vec<CoreState>,
    ) -> Result<Vec<Effect>, String> {
        if !valid_text(&session_id) || cores.len() != self.config.cores.len() {
            return Err("Connection must describe every configured core".into());
        }
        let mut bound = BTreeMap::new();
        let mut endpoints = std::collections::BTreeSet::new();
        for core in cores {
            self.validate_core(&core)?;
            if !endpoints.insert(core.endpoint.clone())
                || bound.insert(core.role.clone(), core).is_some()
            {
                return Err("Core roles and endpoint bindings must be unique".into());
            }
        }
        let incarnation = self
            .next_incarnation
            .checked_add(1)
            .ok_or("Session incarnation exhausted")?;
        let effects = self.invalidate(None, "Session connected; inspection needs a fresh read");
        self.next_incarnation = incarnation;
        self.connection = Some(Connection {
            incarnation,
            session_id,
            sequence,
            synchronized: true,
            cores: bound,
        });
        Ok(effects)
    }

    pub fn disconnect(&mut self) -> Vec<Effect> {
        self.connection = None;
        self.invalidate(None, "Disconnected")
    }

    /// Sequence is supplied by the ordered client adapter, not invented by a view.
    /// A reliable-event gap requires a new complete snapshot before any reads.
    pub fn observe(
        &mut self,
        incarnation: u64,
        sequence: u64,
        core: CoreState,
    ) -> Result<Vec<Effect>, String> {
        self.observe_many(incarnation, sequence, vec![core])
    }

    /// Includes events unrelated to a core. Their real sequence still advances
    /// the watermark; a view must not invent consecutive core-only event numbers.
    pub fn observe_many(
        &mut self,
        incarnation: u64,
        sequence: u64,
        cores: Vec<CoreState>,
    ) -> Result<Vec<Effect>, String> {
        let Some(connection) = &self.connection else {
            return Ok(vec![]);
        };
        if connection.incarnation != incarnation || sequence <= connection.sequence {
            return Ok(vec![]);
        }
        if sequence != connection.sequence.saturating_add(1) || !connection.synchronized {
            return Ok(self.desynchronize(sequence, "Debug events need resynchronization"));
        }
        let mut changed = vec![];
        let mut roles = std::collections::BTreeSet::new();
        for core in &cores {
            if let Err(reason) = self.validate_core(core) {
                return Ok(self.desynchronize(sequence, &reason));
            }
            let previous = &connection.cores[&core.role];
            if !roles.insert(&core.role)
                || core.endpoint != previous.endpoint
                || core.state_revision < previous.state_revision
                || core.stop_id < previous.stop_id
                || core.source_revision < previous.source_revision
                || (core.state_revision == previous.state_revision && core.state != previous.state)
                || (core.source_revision == previous.source_revision
                    && core.artifacts != previous.artifacts)
            {
                return Ok(self.desynchronize(sequence, "Debug events need resynchronization"));
            }
            if previous != core {
                changed.push(core.role.clone());
            }
        }
        let connection = self.connection.as_mut().expect("checked connection");
        connection.sequence = sequence;
        for core in cores {
            connection.cores.insert(core.role.clone(), core);
        }
        Ok(changed
            .into_iter()
            .flat_map(|role| self.invalidate(Some(&role), "Core or source context changed"))
            .collect())
    }

    fn validate_core(&self, core: &CoreState) -> Result<(), String> {
        let config = self
            .config
            .core(&core.role)
            .ok_or("Unknown logical core role")?;
        if !valid_text(&core.endpoint)
            || core.artifacts.len() != config.images.len()
            || config.images.iter().any(|image| {
                !core
                    .artifacts
                    .get(&image.id)
                    .is_some_and(|id| valid_text(id))
            })
        {
            return Err(format!(
                "Core {} needs an endpoint and every exact artifact identity",
                core.role.0
            ));
        }
        Ok(())
    }

    fn desynchronize(&mut self, sequence: u64, reason: &str) -> Vec<Effect> {
        if let Some(connection) = &mut self.connection {
            connection.sequence = sequence;
            connection.synchronized = false;
            for state in connection.cores.values_mut() {
                state.state = RunState::Unknown;
            }
        }
        self.invalidate(None, reason)
    }

    pub(crate) fn invalidate(&mut self, role: Option<&CoreRole>, reason: &str) -> Vec<Effect> {
        let mut effects = vec![];
        for panel in self
            .panels
            .values_mut()
            .filter(|p| role.is_none_or(|r| &p.selection.core_role == r))
        {
            if let Some(request) = panel.pending.take() {
                effects.push(Effect::CancelRead(request.id));
            }
            panel.status = crate::PanelStatus::Unavailable(reason.into());
        }
        effects
    }

    pub fn pending_reads(&self) -> impl Iterator<Item = RequestId> + '_ {
        self.panels
            .values()
            .filter_map(|panel| panel.pending.as_ref().map(|request| request.id))
    }
}
