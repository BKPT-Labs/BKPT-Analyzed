// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use crate::{PeripheralCatalog, SymbolWatch};

impl Worker {
    pub(super) async fn read_peripherals(
        &mut self,
        panel: m::PanelId,
        role: m::config::CoreRole,
        filter: String,
    ) -> std::result::Result<(), String> {
        if filter.len() > 1024 || filter.chars().any(char::is_control) {
            return Err("Enter a shorter register filter".into());
        }
        let path = self
            .state
            .setup
            .svd(&role)
            .ok_or("Set this core's SVD file in Setup, then Save and refresh Peripherals")?;
        let client = if self.client().is_ok() {
            self.client()?
        } else {
            let c = self.prepare(self.state.setup.clone()).await?;
            self.state.view.busy = None;
            c
        };
        let request = PeripheralCatalog {
            role,
            path,
            filter,
            generation: self
                .state
                .view
                .peripherals
                .get(&panel)
                .map_or(1, |c| c.generation + 1),
            loading: true,
            registers: vec![],
            error: None,
        };
        self.state
            .view
            .peripherals
            .insert(panel, std::sync::Arc::new(request.clone()));
        self.tasks.spawn(async move {
            let result = load(&client, &request).await;
            Job::Peripherals(panel, request, result)
        });
        Ok(())
    }
    pub(super) fn finish_peripherals(
        &mut self,
        panel: m::PanelId,
        mut request: PeripheralCatalog,
        result: std::result::Result<(u64, Vec<r::SvdRegister>), String>,
    ) {
        if self
            .state
            .view
            .peripherals
            .get(&panel)
            .is_none_or(|c| c.generation != request.generation || c.role != request.role)
            || self.state.setup.svd(&request.role).as_ref() != Some(&request.path)
        {
            return;
        }
        request.loading = false;
        match result {
            Ok((_, rows)) => request.registers = rows,
            Err(error) => request.error = Some(error),
        }
        self.state
            .view
            .peripherals
            .insert(panel, std::sync::Arc::new(request));
    }
}

async fn load(
    client: &Client,
    request: &PeripheralCatalog,
) -> std::result::Result<(u64, Vec<r::SvdRegister>), String> {
    let mut rows = vec![];
    let mut offset = 0;
    let mut identity = None;
    loop {
        let reply = client
            .call::<op::SvdRegisters>(
                a::SvdRegisters {
                    svd: request.path.to_string_lossy().into_owned(),
                    filter: request.filter.clone(),
                    offset,
                    limit: 128,
                },
                CallOptions::default(),
            )
            .await
            .map_err(|e| e.to_string())?;
        if identity
            .as_ref()
            .is_some_and(|id| id != &reply.result.svd_identity)
        {
            return Err("SVD changed while loading. Refresh Peripherals.".into());
        }
        identity = Some(reply.result.svd_identity);
        rows.extend(reply.result.registers);
        match reply.result.next_offset {
            Some(next) if next > offset && next <= 20000 => offset = next,
            Some(_) => {
                return Err(
                    "SVD listing exceeded its bounded page limit. Narrow the filter.".into(),
                )
            }
            None => return Ok((reply.event_sequence, rows)),
        }
    }
}

/// Re-resolve before programming address-based hardware. Saved UI metadata is not authority.
pub(super) async fn resolve(client: &Client, intent: &SymbolWatch) -> Result<SymbolWatch> {
    let expected = intent
        .peripheral
        .as_ref()
        .ok_or_else(|| invalid("Not a register watch"))?;
    let page = client
        .call::<op::SvdRegisters>(
            a::SvdRegisters {
                svd: intent.elf.to_string_lossy().into_owned(),
                filter: format!("{}.{}", expected.peripheral, expected.register),
                offset: 0,
                limit: 128,
            },
            CallOptions::default(),
        )
        .await?;
    let row = page
        .result
        .registers
        .iter()
        .find(|r| r.peripheral == expected.peripheral && r.register == expected.register)
        .ok_or_else(|| invalid("Register is no longer in this SVD. Reload Peripherals."))?;
    let current = SymbolWatch::from_peripheral(row).map_err(invalid)?;
    let mut expected = expected.clone();
    expected.allow_watchpoint_reads = false;
    let same_path = current.elf == intent.elf ||
        std::fs::canonicalize(&current.elf).ok().zip(std::fs::canonicalize(&intent.elf).ok())
            .is_some_and(|(current, intended)| current == intended);
    if current.peripheral.as_ref() != Some(&expected) || !same_path {
        return Err(invalid(
            "SVD metadata changed. Remove this watch and select it again in Peripherals.",
        ));
    }
    Ok(current)
}
pub(super) fn invalid(message: impl Into<String>) -> Error {
    Error {
        code: "bad_arguments".into(),
        message: message.into(),
        outcome: Outcome::NotSent,
        remote: None,
    }
}
