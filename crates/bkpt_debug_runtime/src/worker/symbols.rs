// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use crate::{SymbolCatalog, SymbolContext};
use p::inspection as i;
use std::sync::Arc;

impl Worker {
    pub(super) fn symbol_context(
        &self,
        role: &m::config::CoreRole,
    ) -> std::result::Result<SymbolContext, String> {
        self.state
            .setup
            .session
            .core(role)
            .ok_or("Unknown symbol core")?;
        let core = self
            .state
            .model
            .connection()
            .and_then(|c| c.cores().get(role));
        Ok(SymbolContext {
            role: role.clone(),
            session: core
                .and_then(|_| self.state.model.connection())
                .map(|c| c.session_id().into()),
            source_revision: core.map(|c| c.source_revision),
            identities: core.map(|c| c.artifacts.clone()).unwrap_or_default(),
        })
    }
    pub(super) async fn read_symbols(
        &mut self,
        panel: m::PanelId,
        role: m::config::CoreRole,
        filter: String,
        image: Option<String>,
    ) -> std::result::Result<(), String> {
        if filter.len() > 1024 || filter.chars().any(char::is_control) {
            return Err("Enter a shorter symbol filter".into());
        }
        let context = self.symbol_context(&role)?;
        let client = if self.client().is_ok() {
            self.client()?
        } else {
            let client = self.prepare(self.state.setup.clone()).await?;
            self.state.view.busy = None;
            client
        };
        let config = self.state.setup.effective_config()?;
        let core = config.core(&role).ok_or("Unknown symbol core")?;
        if image
            .as_ref()
            .is_some_and(|image| !core.images.iter().any(|i| &i.id.0 == image))
        {
            return Err("Unknown ELF image".into());
        }
        let images: Vec<_> = core
            .images
            .iter()
            .filter(|i| image.as_ref().is_none_or(|id| id == &i.id.0))
            .map(|i| (i.id.clone(), self.state.setup.path(&i.elf)))
            .collect();
        let options = if context.session.is_some() {
            self.state.require_operation(&role, "symbols.list")?;
            let mut options = self.scoped(&role)?;
            options.expected_state_revision = None;
            Some(options)
        } else {
            None
        };
        self.symbol_generation = self.symbol_generation.checked_add(1)
            .ok_or("Symbol request counter exhausted")?;
        let generation = self.symbol_generation;
        let catalog = SymbolCatalog {
            context,
            filter,
            image,
            generation,
            loading: true,
            symbols: Default::default(),
            truncated: false,
            error: None,
        };
        self.state.view.symbols.insert(panel, catalog.clone());
        self.tasks.spawn(async move {
            Job::Symbols(
                panel,
                catalog.clone(),
                load(client, catalog, images, options).await,
            )
        });
        Ok(())
    }
    pub(super) fn finish_symbols(
        &mut self,
        panel: m::PanelId,
        request: SymbolCatalog,
        result: std::result::Result<(u64, SymbolCatalog), String>,
    ) {
        if self
            .state
            .view
            .symbols
            .get(&panel)
            .is_none_or(|c| c.generation != request.generation)
            || !request.context.current(self.state.model.connection())
        {
            return;
        }
        let catalog = match result {
            Ok((_, mut catalog)) => {
                catalog.loading = false;
                catalog
            }
            Err(e) => {
                let mut c = request;
                c.loading = false;
                c.error = Some(e);
                c
            }
        };
        self.state.view.symbols.insert(panel, catalog);
    }
}
async fn load(
    client: Client,
    mut catalog: SymbolCatalog,
    images: Vec<(m::config::ImageId, std::path::PathBuf)>,
    options: Option<CallOptions>,
) -> std::result::Result<(u64, SymbolCatalog), String> {
    let mut sequence = 0;
    if let Some(options) = options {
        for offset in (0..1000).step_by(200) {
            let args = i::SymbolsList {
                        filter: catalog.filter.clone(),
                        image_id: catalog.image.clone(),
                        offset,
                        limit: 200,
                    };
            let first = client.call::<op::SymbolsList>(args.clone(), options.clone()).await;
            // Launch may finish its run-to while the first catalog page is in
            // flight. ELF identity is independent of that halt; retry this read
            // once, then retain the usual source/session fences below.
            let reply = if first.as_ref().is_err_and(|e| e.code == "stale_state") {
                tokio::time::sleep(Duration::from_millis(100)).await;
                client.call::<op::SymbolsList>(args, options.clone()).await
            } else { first }.map_err(|e| e.to_string())?;
            if reply.session_id != catalog.context.session
                || Some(reply.result.source_revision) != catalog.context.source_revision
            {
                return Err("The loaded ELF images changed. Refresh Symbols.".into());
            }
            sequence = reply.event_sequence;
            catalog.truncated = reply.result.next_offset.is_some();
            Arc::make_mut(&mut catalog.symbols).extend(reply.result.symbols);
            if !catalog.truncated {
                break;
            }
        }
    } else {
        for (id, elf) in images {
            let mut identity = None;
            for offset in (0..1000).step_by(200) {
                let reply = client
                    .call::<op::ElfSymbols>(
                        i::ElfSymbols {
                            elf: elf.to_string_lossy().into_owned(),
                            filter: catalog.filter.clone(),
                            offset,
                            limit: 200,
                        },
                        CallOptions::default(),
                    )
                    .await
                    .map_err(|e| e.to_string())?;
                if identity
                    .as_ref()
                    .is_some_and(|old| old != &reply.result.elf_identity)
                {
                    return Err("ELF changed during symbol loading. Refresh Symbols.".into());
                }
                identity = Some(reply.result.elf_identity.clone());
                catalog
                    .context
                    .identities
                    .insert(id.clone(), reply.result.elf_identity);
                sequence = reply.event_sequence;
                let more = reply.result.next_offset.is_some();
                Arc::make_mut(&mut catalog.symbols)
                    .extend(reply.result.symbols.into_iter().map(|mut symbol| {
                        symbol.image_id = id.0.clone();
                        symbol
                    }));
                if !more {
                    break;
                }
                if offset == 800 {
                    catalog.truncated = true;
                }
            }
        }
    }
    Arc::make_mut(&mut catalog.symbols)
        .retain(|s| !s.function && s.address > 0 && (s.size > 0 || s.name.starts_with("__")));
    Ok((sequence, catalog))
}
