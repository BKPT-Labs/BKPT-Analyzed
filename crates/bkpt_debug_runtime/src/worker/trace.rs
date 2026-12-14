// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use crate::{
    HardwareBinding, ResourceSnapshot, SymbolContext, SymbolWatch, TraceSettings, WatchSource,
};

impl Worker {
    pub(super) fn read_resources(
        &mut self,
        role: m::config::CoreRole,
    ) -> std::result::Result<(), String> {
        // This is automatic background inventory. A queued request may race a
        // user execution command; defer it without leaving a global error.
        if self.state.setup.uses_simulator() || self.state.execution.pending(&role).is_some() {
            return Ok(());
        }
        self.can_read()?;
        self.can_read_core(&role)?;
        let context = self.symbol_context(&role)?;
        let core = self
            .state
            .model
            .connection()
            .and_then(|c| c.cores().get(&role))
            .ok_or("Attach to read hardware resources")?;
        let mut request = ResourceSnapshot {
            context,
            state_revision: core.state_revision,
            breakpoint_revision: self
                .state
                .view
                .breakpoint_revisions
                .get(&role)
                .copied()
                .unwrap_or(0),
            pending: true,
            resources: None,
            error: None,
        };
        if let Err(e) = self.state.require_operation(&role, "core.resources") {
            request.error = Some(e);
            request.pending = false;
            self.state.view.resources.insert(role, request);
            return Ok(());
        }
        let client = self.client()?;
        let options = self.scoped(&role)?;
        self.state.view.resources.insert(role, request.clone());
        self.tasks.spawn(async move {
            Job::Resources(
                request,
                client.call::<op::CoreResources>(a::Empty {}, options).await,
            )
        });
        Ok(())
    }
    pub(super) fn finish_resources(
        &mut self,
        mut request: ResourceSnapshot,
        result: Result<Reply<p::resources::Resources>>,
    ) {
        let role = request.context.role.clone();
        if !request.current(
            self.state.model.connection(),
            self.state
                .view
                .breakpoint_revisions
                .get(&role)
                .copied()
                .unwrap_or(0),
        ) {
            self.state.view.resources.remove(&role);
            return;
        }
        request.pending = false;
        match result {
            Ok(reply)
                if reply.session_id == request.context.session
                    && reply.state_revision == Some(request.state_revision) =>
            {
                request.resources = Some(reply.result)
            }
            Ok(_) => {
                request.error =
                    Some("Resource inventory belongs to an earlier stop. Refresh.".into())
            }
            Err(e) => request.error = Some(e.to_string()),
        }
        self.state.view.resources.insert(role, request);
    }
}
fn invalid(message: impl Into<String>) -> Error {
    Error {
        code: "bad_arguments".into(),
        message: message.into(),
        outcome: Outcome::NotSent,
        remote: None,
    }
}
pub(super) async fn start(
    client: &Client,
    intents: &[SymbolWatch],
    context: &SymbolContext,
    settings: &TraceSettings,
    channels: &crate::TraceChannels,
    options: CallOptions,
) -> Result<(Reply<r::ActivityStatus>, Vec<HardwareBinding>)> {
    let mut watches = vec![];
    let mut bindings = vec![];
    for intent in intents
        .iter()
        .filter(|i| i.enabled && i.source.hardware())
    {
        let (address, size, scalar) = if let Some(peripheral) = &intent.peripheral {
            super::peripherals::resolve(client, intent).await?;
            (u32::try_from(peripheral.address).map_err(|_| invalid("Toolkit data trace supports 32-bit addresses"))?, peripheral.size_bits / 8, intent.scalar)
        } else {
        let info = client
            .call::<op::SymbolInfo>(
                p::inspection::SymbolInfo {
                    name: intent.name.clone(),
                    image_id: Some(intent.image.clone()),
                    frame: None,
                },
                options.clone(),
            )
            .await?;
        let size = intent
            .scalar
            .map(|s| s.bytes())
            .or(info.result.size)
            .unwrap_or(0);
        if info.session_id != context.session
            || Some(info.result.source_revision) != context.source_revision
            || info.result.image_id.as_deref() != Some(&intent.image)
            || ![1, 2, 4].contains(&size)
            || info.result.address.is_none()
            || size > info.result.size.unwrap_or(0)
        {
            return Err(invalid(format!("{} · {}: data trace needs 1, 2 or 4 bytes in the selected ELF; choose a scalar interpretation for an aggregate prefix.",intent.image,intent.name)));
        }
        (info.result.address.unwrap(), size, intent.scalar.or_else(|| match info.result.r#type.as_deref() {
            Some("float") => Some(crate::ScalarType::F32), _ => None,
        }))
        };
        let function = match intent.source {
            WatchSource::DataRead => p::dwt::Function::DataR,
            WatchSource::DataAccess => p::dwt::Function::DataRw,
            _ => p::dwt::Function::DataW,
        };
        let watch = p::dwt::Watch {
            addr: format!("0x{address:x}"),
            size: size as u8,
            function,
            pc: false,
            name: format!("{}:{}", intent.image, intent.name)
                .chars()
                .take(47)
                .collect(),
        };
        if !watch.valid() {
            return Err(invalid(
                "Data trace needs aligned storage supported by the core",
            ));
        }
        bindings.push(HardwareBinding {
            image: intent.image.clone(),
            name: intent.name.clone(),
            address,
            size: size as u8,
            scalar,
        });
        watches.push(watch);
    }
    let parent = std::env::temp_dir().join("bkpt-traces");
    let directory = parent.clone();
    tokio::task::spawn_blocking(move || std::fs::create_dir_all(directory))
        .await
        .map_err(|e| invalid(e.to_string()))?
        .map_err(|e| invalid(e.to_string()))?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|e| invalid(e.to_string()))?
        .as_nanos();
    let output = parent.join(format!("capture-{}-{stamp}", std::process::id()));
    let explicit = options.scope.as_ref().is_some_and(|s| s.core_id != "default");
    settings.validate(true).map_err(invalid)?;
    channels.validate().map_err(invalid)?;
    let args = a::TraceStart {
        output,
        cpu_hz: settings.cpu_hz,
        trace_hz: explicit.then_some(settings.trace_hz),
        swo_hz: settings.swo_hz,
        itm_port: if channels.itm_ports == 0 { 0 } else { channels.itm_ports.trailing_zeros() },
        itm_ports: (channels.itm_ports != 0).then_some(channels.itm_ports),
        itm_enabled: channels.itm_ports != 0,
        adopt_itm: channels.itm_ports != 0,
        exceptions: channels.exceptions,
        counters: channels.counters.clone(),
        watches,
        pc_sample_cycles: channels.pc_sample_cycles,
        timestamps: 1,
        continuous: true,
        duration_ms: 10000,
        history_limit: 128,
    };
    Ok((
        client.call::<op::TraceStart>(args, options).await?,
        bindings,
    ))
}
