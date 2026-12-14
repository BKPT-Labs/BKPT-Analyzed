// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use crate::{SymbolContext, SymbolWatch};

impl Worker {
    pub(super) fn symbol_watchpoint(
        &mut self,
        context: SymbolContext,
        symbol: SymbolWatch,
        access: String,
    ) -> std::result::Result<(), String> {
        self.can_read()?;
        self.can_read_core(&context.role)?;
        if context.session.is_none() || !context.current(self.state.model.connection()) {
            return Err("Refresh Symbols after attaching before setting a watchpoint".into());
        }
        self.state
            .require_operation(&context.role, "watchpoint.add")?;
        let client = self.client()?;
        let options = self.scoped(&context.role)?;
        let access =
            serde_json::from_value(serde_json::Value::String(access)).map_err(|e| e.to_string())?;
        self.state.view.busy = Some("Setting symbol watchpoint".into());
        self.tasks.spawn(async move {
            let result = add(client, &context, &symbol, access, options).await;
            Job::SymbolPoint(context, symbol, result)
        });
        Ok(())
    }
    pub(super) fn finish_symbol_point(
        &mut self,
        context: SymbolContext,
        symbol: SymbolWatch,
        result: Result<Reply<r::Watchpoint>>,
    ) {
        if let Ok(reply) = &result {
            if context.current(self.state.model.connection()) {
                self.state.symbol_points.insert(
                    (
                        context.role.clone(),
                        format!("watch:{}", reply.result.watchpoint.number),
                    ),
                    (context.clone(), symbol),
                );
            }
        }
        self.finish_breakpoint_mutation(context.role, result.map(|reply| reply.event_sequence));
    }
}
async fn add(
    client: Client,
    context: &SymbolContext,
    symbol: &SymbolWatch,
    access: a::Access,
    options: CallOptions,
) -> Result<Reply<r::Watchpoint>> {
    if let Some(peripheral) = &symbol.peripheral {
        let resolved = super::peripherals::resolve(&client, symbol).await?;
        if !resolved.read_safe() && !peripheral.allow_watchpoint_reads {
            return Err(super::peripherals::invalid("GDB may read this register while reporting a watchpoint. Choose the explicit allow-GDB-reads action or use DWT trace."));
        }
        return client.call::<op::WatchpointAdd>(a::Watchpoint {
            address: format!("0x{:x}", peripheral.address), size: peripheral.size_bits / 8,
            access, allow_side_effects: true,
        }, options).await;
    }
    let info = client
        .call::<op::SymbolInfo>(
            p::inspection::SymbolInfo {
                name: symbol.name.clone(),
                image_id: Some(symbol.image.clone()),
                frame: None,
            },
            options.clone(),
        )
        .await?;
    let valid = info.session_id == context.session
        && Some(info.result.source_revision) == context.source_revision
        && info.result.image_id.as_deref() == Some(&symbol.image);
    let size = info.result.size.unwrap_or(0);
    if !valid || info.result.address.is_none() || ![1, 2, 4, 8, 16, 32].contains(&size) {
        return Err(Error{code:"bad_arguments".into(),message:"Choose a data symbol of 1, 2, 4, 8, 16 or 32 bytes in the current ELF. Use a field or array element for larger objects.".into(),outcome:Outcome::NotSent,remote:None});
    }
    client
        .call::<op::WatchpointAdd>(
            a::Watchpoint {
                address: format!("0x{:x}", info.result.address.unwrap()),
                size,
                access,
                allow_side_effects: true,
            },
            options,
        )
        .await
}
