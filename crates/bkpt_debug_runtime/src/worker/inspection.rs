// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;

impl Worker {
    pub(super) async fn pump_deferred_inspections(&mut self) {
        if self.state.view.busy.is_some() { return; }
        while self.reads.len() < Self::MAX_ACTIVE_READS {
            let Some((_, (epoch, command))) = self.deferred_inspections.pop_first() else { break };
            if let Err(reason) = self.command_at(epoch, command).await {
                self.state.view.record_error(reason);
            }
        }
        for (_, (epoch, context)) in std::mem::take(&mut self.deferred_source_reads) {
            if epoch == self.state.view.session_epoch && context.matches(self.state.model.connection()) {
                if self.can_read().is_err() || self.can_read_core(&context.role).is_err()
                    || self.state.model.connection().and_then(|connection| connection.cores().get(&context.role))
                        .is_none_or(|core| core.state != m::RunState::Halted)
                {
                    self.deferred_source_reads.insert(context.role.clone(), (epoch, context));
                    continue;
                }
                if let Err(reason) = self.read_source_breakpoints(context) {
                    self.state.view.record_error(reason);
                }
            }
        }
    }

    fn can_inspect_panel(&self, panel: m::PanelId) -> std::result::Result<(), String> {
        self.can_read()?;
        let role = &self
            .state
            .model
            .panel(panel)
            .ok_or("View is not pinned")?
            .selection()
            .core_role;
        self.can_read_core(role)
    }
    pub(super) fn inspect_panel(
        &mut self,
        panel: m::PanelId,
        query: m::InspectionQuery,
    ) -> std::result::Result<(), String> {
        self.can_inspect_panel(panel)?;
        let effects = self.state.model.inspect(panel, query)?;
        self.effects(effects);
        Ok(())
    }
    pub(super) fn expand_panel(
        &mut self,
        panel: m::PanelId,
        expansion: m::Expansion,
    ) -> std::result::Result<(), String> {
        self.can_inspect_panel(panel)?;
        let effects = self.state.model.expand(panel, expansion)?;
        self.effects(effects);
        Ok(())
    }
}
