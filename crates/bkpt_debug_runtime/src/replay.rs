// SPDX-License-Identifier: GPL-3.0-or-later
//! File observations projected into the ordinary debugger presentation models.
//! This provider has no client, process, or command transport.
use crate::{Snapshot, config::Setup, recordings as recording};
use bkpt_client::{EventBody, protocol::results as r};
use bkpt_debug_model::{
    self as m,
    config::{CoreRole, ImageId},
};
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::sync::Arc;

pub fn setup(playback: &recording::Playback, project: Option<&Setup>) -> Setup {
    let mut setup = project
        .cloned()
        .unwrap_or_else(|| Setup::draft(std::env::temp_dir()));
    setup.launch_artifacts = None;
    if playback.cores.is_empty() {
        return setup;
    }
    let configured = std::cell::OnceCell::new();
    let mut roles = std::collections::BTreeSet::new();
    let (cores, bindings) = playback
        .cores
        .iter()
        .enumerate()
        .map(|(index, stop)| {
            let role = project
                .and_then(|project| role_for(project, &stop.core.core_id).ok())
                .filter(|role| roles.insert(role.clone()))
                .unwrap_or_else(|| {
                    let mut suffix = index;
                    loop {
                        let candidate = CoreRole(format!("recorded-{suffix}"));
                        if !roles.contains(&candidate)
                            && project
                                .is_none_or(|project| project.session.core(&candidate).is_none())
                        {
                            break candidate;
                        }
                        suffix += 1;
                    }
                });
            roles.insert(role.clone());
            // A role routes panel reads. An AP endpoint or a matching CPU type alone
            // cannot identify the board whose labels and peripheral definitions apply.
            let verified = project.and_then(|project| {
                let binding = project.local.cores.get(&role);
                if binding.and_then(|b| b.cpuid).zip(stop.core.cpuid)
                    .is_some_and(|(expected, observed)| expected != observed) {
                    return None;
                }
                let core = configured.get_or_init(|| project.effective_config().ok()).as_ref()?.core(&role)?;
                let image = core.images.iter().find(|image| image.id == core.primary_image)?;
                stop.core.elf.as_ref().is_some_and(|elf| elf.is_absolute()
                    && crate::peripherals::same_svd_path(&project.path(&image.elf), elf))
                    .then_some((core, binding))
            });
            let mut binding = verified.and_then(|(_, binding)| binding).cloned().unwrap_or_default();
            binding.endpoint = Some(stop.core.core_id.clone());
            binding.cpuid = stop.core.cpuid;
            binding.image_paths.clear();
            let core = m::config::CoreConfig {
                label: verified.map_or_else(|| stop.core.core_id.clone(), |(core, _)| core.label.clone()),
                role: role.clone(),
                primary_image: ImageId(stop.core.image_set.primary_image.clone()),
                run_to: None,
                images: stop
                    .core
                    .image_set
                    .images
                    .iter()
                    .map(|image| m::config::ImageConfig {
                        id: ImageId(image.id.clone()),
                        elf: image.elf.to_string_lossy().into_owned(),
                        extra: serde_json::Map::from_iter([(
                            "security".into(),
                            serde_json::json!(image.security),
                        )]),
                    })
                    .collect(),
                extra: Default::default(),
            };
            (core, (role, binding))
        })
        .unzip();
    setup.session.cores = cores;
    setup.local.cores = bindings;
    setup.session.breakpoints.clear();
    setup
}

pub fn snapshot(playback: &recording::Playback, setup: &Setup) -> Result<Snapshot, String> {
    let setup = self::setup(playback, Some(setup));
    let mut state = crate::state::State::new(setup.clone())?;
    state.view.recorded_mode = true;
    if playback.cores.is_empty() {
        return Ok(state.view);
    }
    let cores = playback
        .cores
        .iter()
        .map(|stop| {
            let role = role_for(&setup, &stop.core.core_id)?;
            Ok(m::CoreState {
                role,
                endpoint: stop.core.core_id.clone(),
                state: match stop.core.state.as_str() {
                    "halted" => m::RunState::Halted,
                    "running" => m::RunState::Running,
                    _ => m::RunState::Unknown,
                },
                state_revision: stop.core.state_revision,
                stop_id: stop.core.stop_id,
                source_revision: stop.core.source_revision,
                artifacts: stop
                    .core
                    .image_identities
                    .iter()
                    .map(|(id, hash)| (ImageId(id.clone()), hash.clone()))
                    .collect(),
                capabilities: Default::default(),
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    state.model.connect(
        playback.cores[0].session_id.clone(),
        playback.cursor_seq,
        cores,
    )?;
    state.view.connection = state.model.connection().cloned();
    for stop in &playback.cores {
        state.view.events.recorded_time_us =
            stop.elapsed_ns.parse::<u64>().ok().map(|time| time / 1000);
        state.journal_core(&stop.core);
    }
    for halted in &playback.halted {
        let stop = &halted.stop;
        let role = role_for(&setup, &stop.core.core_id)?;
        let Some(connection) = state.model.connection() else { continue };
        let Some(context) = crate::HaltContext::capture(connection, &role) else { continue };
        if context.session != stop.session_id || context.stop_id != stop.core.stop_id
            || context.state_revision != stop.core.state_revision
            || connection.cores()[&role].source_revision != stop.core.source_revision {
            continue;
        }
        let Some(analysis) = halted.fault.value.as_ref().filter(|_| halted.fault.status == recording::Availability::Captured) else { continue };
        let fault = state.view.faults.entry(role).or_default();
        match crate::FaultCapture::from_analysis(context, stop.core.source_revision, analysis) {
            Ok(mut capture) => {
                for observation in playback.observations.iter().filter(|value| value.op == "memory.disassemble"
                    && value.core_id.as_deref() == Some(&stop.core.core_id) && value.context_id.is_none()) {
                    if let Ok(rows) = decode::<r::Disassembly>(&observation.value) {
                        for row in rows.instructions { capture.resolve(row); }
                    }
                }
                fault.capture = Some(Arc::new(capture));
            }
            Err(error) => fault.error = Some(error),
        }
    }
    for observation in &playback.observations {
        let Some(endpoint) = &observation.core_id else {
            continue;
        };
        let Ok(role) = role_for(&setup, endpoint) else {
            continue;
        };
        let Some(core) = state.model.connection().and_then(|c| c.cores().get(&role)) else {
            continue;
        };
        let halt = crate::RtosHalt {
            session_id: playback.cores[0].session_id.clone(),
            incarnation: 1,
            stop_id: core.stop_id,
            source_revision: core.source_revision,
        };
        let rtos = state.view.rtos.entry(role.clone()).or_default();
        match observation.op.as_str() {
            "rtos.tasks" => match decode::<r::RtosTasks>(&observation.value) {
                Ok(result) => {
                    rtos.inventory = Some(crate::RtosInventory {
                        halt,
                        role,
                        identities: core.artifacts.clone(),
                        stack_usage: observation.request["stack_usage"]
                            .as_bool()
                            .unwrap_or(false),
                        generation: observation.seq,
                        result: Arc::new(result),
                    });
                    rtos.revision = observation.seq;
                    rtos.error = None;
                }
                Err(error) => rtos.error = Some(error),
            },
            "rtos.task.open" => match decode::<r::RtosTaskContext>(&observation.value) {
                Ok(result) => {
                    rtos.saved = Some(crate::SavedTask {
                        halt,
                        context_id: result.context_id,
                        task: result.task,
                        registers: Arc::new(result.registers),
                        frames: result.frames.len(),
                    })
                }
                Err(error) => rtos.error = Some(error),
            },
            "rtos.detect" => match decode::<r::RtosDetection>(&observation.value) {
                Ok(result) => {
                    rtos.detection = Some(crate::RtosDetected {
                        session_id: halt.session_id,
                        source_revision: halt.source_revision,
                        result: Arc::new(result),
                    })
                }
                Err(error) => rtos.error = Some(error),
            },
            _ => {}
        }
    }
    for sample in &playback.samples {
        if let Ok(value) = decode::<r::Sample>(&sample.value) {
            state.view.events.recorded_time_us = sample
                .elapsed_ns
                .parse::<u64>()
                .ok()
                .map(|time| time / 1000);
            watch_values(&mut state.view, &setup, &value);
            // Reuse the live ITM, DWT, exception, PC and RTOS journal reducers.
            let body = EventBody::Sample(Box::new(decode(&serde_json::json!({
                "type":"event", "event":"activity.sample", "seq":sample.seq.to_string(),
                "session_id":value.session_id, "activity_id":sample.op, "sample":value
            }))?));
            state.journal_event(&body);
        }
    }
    for warning in &playback.warnings {
        state.view.events.push(crate::JournalEvent::new(
            crate::EventKind::Diagnostic,
            "Recording",
            warning,
            Default::default(),
        ));
    }
    Ok(state.view)
}

fn watch_values(snapshot: &mut Snapshot, setup: &Setup, sample: &r::Sample) {
    let Some(connection) = &snapshot.connection else {
        return;
    };
    let Some(core) = connection.cores().values().find(|core| {
        core.endpoint == sample.core_id
            && core.source_revision == sample.source_revision
            && connection.session_id() == sample.session_id
            && sample.image_identities.as_ref().is_none_or(|images| {
                images
                    .iter()
                    .all(|(id, hash)| core.artifacts.get(&ImageId(id.clone())) == Some(hash))
            })
    }) else {
        return;
    };
    let watches = snapshot.live_watches.entry(core.role.clone()).or_default();
    watches.context = Some(crate::SymbolContext {
        role: core.role.clone(),
        session: Some(sample.session_id.clone()),
        source_revision: Some(sample.source_revision),
        identities: core.artifacts.clone(),
    });
    for value in &sample.values {
        let intent = if let Some(symbol) = &value.symbol {
            let Some(image) = setup.session.core(&core.role).and_then(|core| {
                core.images
                    .iter()
                    .find(|image| image.id.0 == symbol.image_id)
            }) else {
                continue;
            };
            crate::SymbolWatch {
                rtos: None,
                peripheral: None,
                image: symbol.image_id.clone(),
                name: symbol.name.clone(),
                elf: image.elf.clone().into(),
                scalar: symbol.scalar_type,
                interval_ms: value.interval_ms,
                event_interval_ms: 50,
                enabled: true,
                source: crate::WatchSource::Poll,
                graph: true,
            }
        } else if let Some(peripheral) = &value.peripheral {
            let Some(address) = crate::parse_address(&value.address) else {
                continue;
            };
            crate::SymbolWatch {
                rtos: None,
                peripheral: Some(crate::PeripheralWatch {
                    svd_identity: peripheral.svd_identity.clone(),
                    peripheral: peripheral.peripheral.clone(),
                    register: peripheral.register.clone(),
                    address,
                    size_bits: peripheral.size_bits,
                    access: peripheral.access.clone(),
                    read_safe: peripheral.read_actions.is_empty(),
                    allow_watchpoint_reads: false,
                }),
                image: "SVD".into(),
                name: format!("{}.{}", peripheral.peripheral, peripheral.register),
                elf: peripheral.svd.clone(),
                scalar: value.scalar.as_ref().map(|scalar| scalar.r#type),
                interval_ms: value.interval_ms,
                event_interval_ms: 50,
                enabled: true,
                source: crate::WatchSource::Poll,
                graph: true,
            }
        } else {
            continue;
        };
        let known = Some(crate::LiveValue {
            sample: sample.clone(),
            value: value.clone(),
        });
        if let Some(row) = watches.rows.iter_mut().find(|row| {
            row.intent.image == intent.image
                && row.intent.name == intent.name
                && row.intent.elf == intent.elf
        }) {
            row.value = known;
        } else {
            watches.rows.push(crate::WatchRow {
                intent,
                value: known,
                series: Default::default(),
                hardware_value: None,
            });
        }
    }
}

pub fn role_for(setup: &Setup, endpoint: &str) -> Result<CoreRole, String> {
    setup
        .local
        .cores
        .iter()
        .find(|(_, binding)| binding.endpoint.as_deref() == Some(endpoint))
        .map(|(role, _)| role.clone())
        .or_else(|| {
            setup
                .session
                .cores
                .iter()
                .find(|core| core.role.0 == endpoint)
                .map(|core| core.role.clone())
        })
        .or_else(|| {
            (setup.session.cores.len() == 1)
                .then(|| setup.session.cores[0].role.clone())
                .filter(|role| {
                    setup
                        .local
                        .cores
                        .get(role)
                        .is_some_and(|binding| binding.endpoint.as_deref() == Some("default"))
                })
        })
        .ok_or_else(|| format!("Recorded core {endpoint} has no project core binding"))
}

pub fn inspection(
    playback: &recording::Playback,
    snapshot: &Snapshot,
    selection: m::Selection,
    query: &m::InspectionQuery,
) -> m::PanelState {
    let result = inspection_context(snapshot, &selection).and_then(|context| {
        read(playback, &context, query).map(|data| m::PanelStatus::Ready { context, data })
    });
    m::PanelState::observed(
        selection,
        result.unwrap_or_else(m::PanelStatus::Unavailable),
    )
}

fn inspection_context(
    snapshot: &Snapshot,
    selection: &m::Selection,
) -> Result<m::InspectionContext, String> {
    let connection = snapshot
        .connection
        .as_ref()
        .ok_or("No core state recorded at this time")?;
    let core = connection
        .cores()
        .get(&selection.core_role)
        .ok_or("Core not captured")?;
    if core.state != m::RunState::Halted {
        return Err("Core was running at this time".into());
    }
    Ok(m::InspectionContext {
        incarnation: connection.incarnation(),
        session_id: connection.session_id().into(),
        endpoint: core.endpoint.clone(),
        selection: selection.clone(),
        state_revision: core.state_revision,
        stop_id: core.stop_id,
        source_revision: core.source_revision,
        artifacts: core.artifacts.clone(),
    })
}

pub fn context_current(snapshot: &Snapshot, context: &m::InspectionContext) -> bool {
    inspection_context(snapshot, &context.selection).is_ok_and(|current| current == *context)
}

fn decode<T: DeserializeOwned>(value: &Value) -> Result<T, String> {
    serde_json::from_value(value.clone())
        .map_err(|error| format!("Invalid recorded reply: {error}"))
}

fn read(
    playback: &recording::Playback,
    context: &m::InspectionContext,
    query: &m::InspectionQuery,
) -> Result<m::InspectionData, String> {
    use m::{InspectionData as D, InspectionQuery as Q};
    let selection = &context.selection;
    let frame_address = matches!(query, Q::Disassembly)
        .then(|| {
            let stack = read(playback, context, &Q::Stack).ok()?;
            let D::Stack(frames) = stack else { return None };
            frames
                .iter()
                .find(|frame| frame.level == selection.frame)
                .filter(|frame| selection.image_id.as_ref().zip(frame.image_id.as_ref())
                    .is_none_or(|(wanted, observed)| wanted.0 == *observed))
                .and_then(|frame| crate::parse_address(&frame.address))
        })
        .flatten();
    let frame_scoped = matches!(
        query,
        Q::Locals
            | Q::Expression(_)
            | Q::Children(_)
            | Q::ChildrenPage { .. }
            | Q::Formatted { .. }
            | Q::Registers
            | Q::ValueInfo(_)
    );
    let mut observations = playback.observations.iter().rev().filter(|observation| {
        if observation.core_id.as_deref() != Some(&context.endpoint) {
            return false;
        }
        if !matches!(
            query,
            Q::Memory { .. } | Q::MemoryExpression { .. } | Q::Breakpoints
        ) && observation.context_id != selection.saved_context
        {
            return false;
        }
        if frame_scoped
            && observation
                .frame_level
                .as_deref()
                .and_then(|level| level.parse::<u32>().ok())
                != Some(selection.frame)
        {
            return false;
        }
        if selection.image_id.as_ref().is_some_and(|image| {
            observation.value["inspection"]["image_id"]
                .as_str()
                .is_some_and(|actual| actual != image.0)
        }) {
            return false;
        }
        match query {
            Q::Locals => observation.op == "variables.locals",
            Q::Stack => observation.op == "stack.list",
            Q::SystemRegisters => observation.op == "registers.system" && selection.saved_context.is_none(),
            Q::Registers => observation.op == "registers.read",
            Q::Breakpoints => observation.op == "breakpoint.list",
            Q::Disassembly => {
                observation.op == "memory.disassemble"
                    && frame_address.is_some_and(|pc| {
                        observation.value["instructions"]
                            .as_array()
                            .is_some_and(|instructions| {
                                instructions.iter().any(|instruction| {
                                    instruction["address"]
                                        .as_str()
                                        .and_then(crate::parse_address)
                                        == Some(pc)
                                })
                            })
                    })
            }
            Q::Globals(filter) => {
                observation.op == "variables.globals"
                    && observation.request["filter"].as_str().unwrap_or("") == filter
            }
            Q::ValueInfo(expression) => {
                observation.op == "symbol.info" && observation.request["name"] == *expression
            }
            Q::Expression(expression) => {
                matches!(
                    observation.op.as_str(),
                    "expression.read" | "variables.children"
                ) && observation.request["expression"] == *expression
            }
            Q::Formatted { expression, format } => {
                observation.op == "expression.read"
                    && observation.request["expression"] == *expression
                    && observation.request["format"] == *format
            }
            Q::Children(expression) => {
                observation.op == "variables.children"
                    && observation.request["expression"] == *expression
            }
            Q::ChildrenPage { expression, from } => {
                observation.op == "variables.children"
                    && observation.request["expression"] == *expression
                    && observation.value["from"].as_u64().unwrap_or(0) == u64::from(*from)
            }
            Q::Memory { address, .. } => {
                observation.op == "memory.read"
                    && observation.request["address"]
                        .as_str()
                        .and_then(crate::parse_address)
                        == Some(*address)
            }
            Q::MemoryExpression { expression, .. } => {
                observation.op == "memory.read"
                    && (expression.is_empty()
                        || observation.request["address"]
                            .as_str()
                            .and_then(crate::parse_address)
                            .zip(crate::parse_address(expression))
                            .is_some_and(|(a, b)| a == b))
            }
        }
    });
    let mut found = observations.next();
    if matches!(query, Q::Stack) {
        // Disassembly reads only through its selected frame. Reuse a deeper
        // same-halt capture only when the newer reply was explicitly capped
        // and its entire prefix still agrees with the preceding observation.
        while let Some(recent) = found {
            let Some(prefix) = recent.value["frames"].as_array() else { break; };
            if prefix.is_empty() || recent.request["limit"].as_u64() != Some(prefix.len() as u64) { break; }
            let Some(previous) = observations.next() else { break; };
            if !previous.value["frames"].as_array().is_some_and(|older| older.starts_with(prefix)) { break; }
            found = Some(previous);
        }
    }
    let value = found
        .map(|observation| observation.value.clone())
        .or_else(|| {
            let halted = playback
                .halted
                .iter()
                .find(|halted| halted.stop.core.core_id == context.endpoint)?;
            match query {
                Q::Stack if selection.saved_context.is_none() => {
                    serde_json::to_value(halted.stack.value.as_ref()?).ok()
                }
                Q::Stack => playback
                    .observations
                    .iter()
                    .rev()
                    .find(|value| {
                        value.op == "rtos.task.open"
                            && value.core_id.as_deref() == Some(&context.endpoint)
                            && value.value["context_id"].as_str()
                                == selection.saved_context.as_deref()
                    })
                    .map(|value| serde_json::json!({"frames":value.value["frames"]})),
                Q::Registers
                    if selection.saved_context.is_none()
                        && selection.frame == 0
                        && halted.stop.core.stopped.as_ref().is_some_and(|stop| {
                            stop.level.as_deref() == Some("0")
                                || (stop.level.is_none() && stop.reason != "frame_selection")
                        }) =>
                {
                    serde_json::to_value(halted.registers.value.as_ref()?).ok()
                }
                _ => None,
            }
        })
        .ok_or("Not captured for this frame and time")?;
    Ok(match query {
        Q::Locals => D::Variables(crate::reads::local_variables(&decode::<r::Locals>(&value)?)),
        Q::Stack => D::Stack(
            decode::<r::Stack>(&value)?
                .frames
                .iter()
                .map(stack_frame)
                .collect(),
        ),
        Q::SystemRegisters => {
            let bank = crate::reads::system_registers(decode(&value)?);
            if !bank.valid() { return Err("Invalid recorded system register bank".into()); }
            D::SystemRegisters(bank)
        }
        Q::Registers => D::Registers(crate::reads::registers(&decode(&value)?)),
        Q::Expression(expression)
            if found.is_some_and(|value| value.op == "variables.children") =>
        {
            D::Variables(vec![crate::reads::expression_variable(
                expression,
                &decode::<r::Children>(&value)?,
            )])
        }
        Q::Expression(expression) | Q::Formatted { expression, .. } => {
            D::Variables(vec![m::Variable { presentation: None,
                name: expression.clone(),
                expression: Some(expression.clone()),
                value: decode::<r::Expression>(&value)?.value,
                type_name: None,
                argument: false,
                child_expression: None,
            }])
        }
        Q::Children(_) | Q::ChildrenPage { .. } => {
            let result: r::Children = decode(&value)?;
            let variables: Vec<_> = result
                .children
                .iter()
                .map(crate::reads::child_variable)
                .collect();
            if matches!(query, Q::ChildrenPage { .. }) {
                let has_more = result.has_more.as_deref() == Some("1")
                    || result
                        .total
                        .parse::<usize>()
                        .is_ok_and(|total| total > result.from as usize + variables.len());
                D::Children(m::VariableChildren {
                    presentation: result.presentation.as_ref().map(crate::reads::variable_presentation),
                    variables,
                    from: result.from,
                    has_more,
                })
            } else {
                D::Variables(variables)
            }
        }
        Q::Memory { .. } | Q::MemoryExpression { .. } => D::Memory(
            decode::<r::Memory>(&value)?
                .memory
                .iter()
                .map(|block| m::MemoryBlock {
                    address: block.begin.clone(),
                    contents: block.contents.clone(),
                    image_id: None,
                    symbol: None,
                })
                .collect(),
        ),
        Q::Breakpoints => D::Breakpoints(
            decode::<r::Breakpoints>(&value)?
                .breakpoints
                .iter()
                .map(crate::reads::breakpoint)
                .collect(),
        ),
        Q::Disassembly => D::Disassembly(
            decode::<r::Disassembly>(&value)?
                .instructions
                .iter()
                .map(|instruction| m::Instruction {
                    address: instruction.address.clone(),
                    function: instruction.function.clone(),
                    function_offset: instruction.offset.as_deref().and_then(crate::parse_address),
                    frame_address: crate::parse_address(&instruction.address)
                        .zip(frame_address)
                        .is_some_and(|(a, b)| a == b),
                    opcodes: instruction.opcodes.clone(),
                    text: instruction.inst.clone(),
                    source: instruction
                        .file
                        .as_ref()
                        .zip(instruction.line)
                        .map(|(path, line)| m::SourceLocation {
                            path: path.clone(),
                            line,
                        }),
                })
                .collect(),
        ),
        Q::Globals(_) => {
            let result: r::Globals = decode(&value)?;
            D::Globals(
                result
                    .globals
                    .iter()
                    .map(|value| m::GlobalVariable {
                        name: value.name.clone(),
                        expression: value.expression.clone(),
                        image_id: value.image_id.clone(),
                        type_name: value.kind.clone(),
                        is_static: value.is_static,
                    })
                    .collect(),
                result.complete,
            )
        }
        Q::ValueInfo(_) => {
            let result: bkpt_client::protocol::inspection::SymbolResult = decode(&value)?;
            D::ValueInfo(m::ValueInfo {
                value: result.value,
                type_name: result.r#type,
                address: result.address.map(u64::from),
                size: result.size,
                image_id: result.image_id,
            })
        }
    })
}

pub fn stack_frame(frame: &r::StackFrame) -> m::StackFrame {
    m::StackFrame {
        level: frame.level.parse().unwrap_or(u32::MAX),
        address: frame.addr.clone(),
        function: frame.func.clone().unwrap_or_else(|| "??".into()),
        presentation: frame.presentation.as_ref().map(|hint| Box::new(m::FramePresentation {
            display_name: hint.display_name.clone(),
            classification: hint.classification.clone(),
            provenance: hint.provenance.clone(),
            language: hint.language.clone(),
        })),
        source: frame
            .fullname
            .as_ref()
            .or(frame.file.as_ref())
            .zip(frame.line.as_ref())
            .and_then(|(path, line)| {
                Some(m::SourceLocation {
                    path: path.clone(),
                    line: line.parse().ok()?,
                })
            }),
        image_id: frame.image_id.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fixture() -> (Setup, recording::Playback) {
        let mut setup = Setup::draft(std::env::temp_dir());
        setup.local.cores.insert(
            "application".into(),
            crate::config::CoreBinding {
                endpoint: Some("default".into()),
                ..Default::default()
            },
        );
        let status = json!({"recording_id":"recording","format":"bkpt-session-v1","metadata":{},"finalized":true,"complete":true,"committed_seq":100,"dropped_at_finalize":0,"error":null});
        let core = json!({"core_id":"cpu-a","state":"halted","state_revision":4,"stop_id":2,"source_revision":1,"elf":"image.elf","image_set":{"primary_image":"recorded-image","images":[{"id":"recorded-image","elf":"image.elf"}]},"image_identities":{"recorded-image":"hash-a"},"symbols_loaded":true,"stopped":{"reason":"breakpoint","source":{}}});
        let stop = json!({"seq":1,"elapsed_ns":"10","session_id":"session","core":core});
        let playback = decode(&json!({"schema_version":1,"recording":status,"cursor_ns":"100","cursor_seq":10,"cores":[stop],"halted":[],"observations":[],"samples":[],"warnings":[]})).unwrap();
        (setup, playback)
    }
    fn observation(
        core: &str,
        frame: u32,
        context: Option<&str>,
        value: &str,
    ) -> recording::RecordedValue {
        decode(&json!({"seq":2,"elapsed_ns":"20","op":"variables.locals","core_id":core,"context_id":context,"frame_level":frame.to_string(),"request":{"frame":frame},"value":{"variables":[{"name":"count","value":value,"type":"int"}]}})).unwrap()
    }
    fn selection(frame: u32, context: Option<&str>) -> m::Selection {
        m::Selection {
            core_role: "application".into(),
            image_id: None,
            frame,
            saved_context: context.map(str::to_owned),
        }
    }
    #[test]
    fn recorded_endpoint_cannot_borrow_an_unrelated_project_cpu_name() {
        let (mut project, mut playback) = fixture();
        let role = project.session.cores[0].role.clone();
        project.session.cores[0].label = "Cortex-M4".into();
        let image = project.session.cores[0].primary_image.clone();
        let binding = project.local.cores.get_mut(&role).unwrap();
        binding.cpuid = Some(0x410f_c241);
        binding.svd = Some("project.svd".into());
        binding.extra.insert("board".into(), json!("project board"));
        binding.image_paths.insert(image, "project-firmware.elf".into());
        playback.cores[0].core.elf = Some(project.path("project-firmware.elf"));
        playback.cores[0].core.cpuid = Some(0x411f_c271);
        let recorded = setup(&playback, Some(&project));
        assert_eq!(recorded.session.cores[0].label, "cpu-a");
        assert_eq!(recorded.local.cores[&role].cpuid, Some(0x411f_c271));
        assert_eq!(recorded.local.cores[&role].svd, None, "a conflicting CPU vetoes a path match");
        playback.cores[0].core.cpuid = Some(0x410f_c241);
        let same = setup(&playback, Some(&project));
        assert_eq!(same.session.cores[0].label, "Cortex-M4");
        assert_eq!(same.local.cores[&role].svd.as_deref(), Some("project.svd"));
        assert_eq!(same.local.cores[&role].extra["board"], "project board");
        playback.cores[0].core.elf = Some(project.path("other-board-firmware.elf"));
        let other_board = setup(&playback, Some(&project));
        assert_eq!(other_board.session.cores[0].label, "cpu-a");
        assert_eq!(other_board.local.cores[&role].svd, None);
        assert!(other_board.local.cores[&role].extra.is_empty());
        playback.cores[0].core.cpuid = None;
        assert_eq!(setup(&playback, Some(&project)).session.cores[0].label, "cpu-a");
        playback.cores[0].core.elf = Some(project.path("project-firmware.elf"));
        assert_eq!(setup(&playback, Some(&project)).session.cores[0].label, "Cortex-M4");
    }

    #[test]
    #[cfg(windows)]
    fn recorded_verbatim_elf_matches_the_project_binding_on_windows() {
        let (mut project, mut playback) = fixture();
        let role = project.session.cores[0].role.clone();
        let image = project.session.cores[0].primary_image.clone();
        project.session.cores[0].label = "Board firmware".into();
        project.local.cores.get_mut(&role).unwrap().image_paths.insert(image, r"D:\firmware\CM7.elf".into());
        playback.cores[0].core.elf = Some(r"\\?\D:\firmware\CM7.elf".into());
        assert_eq!(setup(&playback, Some(&project)).session.cores[0].label, "Board firmware");
        playback.cores[0].core.elf = Some(r"\\?\E:\firmware\CM7.elf".into());
        assert_eq!(setup(&playback, Some(&project)).session.cores[0].label, "cpu-a");
    }

    #[test]
    fn recorded_images_are_not_renamed_to_current_project_images() {
        let (setup, playback) = fixture();
        let snapshot = snapshot(&playback, &setup).unwrap();
        let core = &snapshot.connection.as_ref().unwrap().cores()[&"application".into()];
        assert_eq!(core.artifacts[&"recorded-image".into()], "hash-a");
        assert!(!core.artifacts.contains_key(&"app".into()));
        assert!(snapshot.recorded_mode);
        assert!(snapshot.controls.cores.is_empty());
    }
    #[test]
    fn inline_frame_reads_keep_core_frame_and_saved_task_identity() {
        let (setup, mut playback) = fixture();
        playback.observations = vec![
            observation("cpu-a", 0, None, "live"),
            observation("cpu-a", 1, None, "caller"),
            observation("cpu-a", 0, Some("task"), "saved"),
            observation("cpu-b", 0, None, "peer"),
        ];
        let snapshot = snapshot(&playback, &setup).unwrap();
        for (frame, task, value) in [
            (0, None, "live"),
            (1, None, "caller"),
            (0, Some("task"), "saved"),
        ] {
            let result = inspection(
                &playback,
                &snapshot,
                selection(frame, task),
                &m::InspectionQuery::Locals,
            );
            let m::PanelStatus::Ready {
                data: m::InspectionData::Variables(values),
                context,
            } = result.status()
            else {
                panic!("{:?}", result.status())
            };
            assert_eq!(values[0].value, value);
            assert_eq!(context.selection.saved_context.as_deref(), task);
        }
        for selection in [selection(2, None), selection(1, Some("task"))] {
            assert!(matches!(
                inspection(&playback, &snapshot, selection, &m::InspectionQuery::Locals).status(),
                m::PanelStatus::Unavailable(_)
            ));
        }
    }
    #[test]
    fn running_core_does_not_show_old_halted_locals() {
        let (setup, mut playback) = fixture();
        playback
            .observations
            .push(observation("cpu-a", 0, None, "old"));
        playback.cores[0].core.state = "running".into();
        let snapshot = snapshot(&playback, &setup).unwrap();
        assert!(
            matches!(inspection(&playback,&snapshot,selection(0,None),&m::InspectionQuery::Locals).status(),m::PanelStatus::Unavailable(reason) if reason.contains("running"))
        );
    }
    #[test]
    fn portable_recording_builds_explicit_roles_without_a_project() {
        let (_, mut playback) = fixture();
        let mut peer = playback.cores[0].clone();
        peer.core.core_id = "cpu-b".into();
        peer.core
            .image_identities
            .insert("recorded-image".into(), "hash-b".into());
        playback.cores.push(peer);
        let setup = setup(&playback, None);
        assert_eq!(setup.session.cores.len(), 2);
        let snapshot = snapshot(&playback, &setup).unwrap();
        let connection = snapshot.connection.as_ref().unwrap();
        assert_eq!(connection.cores()[&"recorded-0".into()].endpoint, "cpu-a");
        assert_eq!(
            connection.cores()[&"recorded-1".into()].artifacts[&"recorded-image".into()],
            "hash-b"
        );
    }
    #[test]
    fn recorded_fault_belongs_to_one_halt_and_only_shows_valid_addresses() {
        let (setup, mut playback) = fixture();
        let report = json!({"caught":"vector-catch","exception":{"number":5,"name":"BusFault"},
            "root_cause":"Precise data bus error","escalated":false,"faults":[{"reg":"BFSR","bit":"PRECISERR","desc":"precise bus error"}],
            "fault_address":{"valid":false,"value":"0xdeadbeef"},"frame":{"trust":"good","pc":"0x500","lr":"0x503","xpsr":"0x01000000"},"raw":{"cfsr":"0x200"}});
        playback.halted.push(recording::Snapshot { schema_version:1, recording:playback.recording.clone(),
            stop:playback.cores[0].clone(), stack:Default::default(), registers:Default::default(), warnings:vec![], scan_complete:true,
            fault:recording::Observation {status:recording::Availability::Captured, value:Some(decode(&json!({
                "report":report,"fault_evidence":true,"provenance":"halt-snapshot"})).unwrap()), ..Default::default()} });
        let mut disassembly = observation("cpu-a",0,None,"");
        disassembly.op = "memory.disassemble".into();
        disassembly.value = json!({"instructions":[{"address":"0x500","opcodes":"00","inst":"nop","func-name":"trigger","file":"main.c","line":17}]});
        playback.observations.push(disassembly);
        let snapshot_at_fault = snapshot(&playback,&setup).unwrap();
        let fault = snapshot_at_fault.faults.values().next().unwrap().capture.as_ref().unwrap();
        assert_eq!(fault.report.capture_label(), "Vector catch");
        assert_eq!(fault.report.address(), None);
        assert_eq!(fault.pc_source.as_ref().unwrap().line, 17);
        assert!(fault.current(snapshot_at_fault.connection.as_ref()));
        playback.cores[0].core.source_revision += 1;
        assert!(snapshot(&playback,&setup).unwrap().faults.is_empty());
        playback.cores[0].core.source_revision -= 1;
        playback.cores[0].core.stop_id += 1;
        assert!(snapshot(&playback,&setup).unwrap().faults.is_empty());
    }

    #[test]
    fn a_later_frame_local_stack_read_preserves_only_agreeing_caller_evidence() {
        let (setup, mut playback) = fixture();
        let top = json!({"level":"0","addr":"0x358","func":"inspect","image_id":"recorded-image"});
        let caller = json!({"level":"1","addr":"0x500","func":"caller","image_id":"recorded-image"});
        let mut full = observation("cpu-a", 0, None, "");
        full.op = "stack.list".into();
        full.request = json!({"limit":128});
        full.value = json!({"frames":[top, caller]});
        let mut narrow = full.clone();
        narrow.seq += 1;
        narrow.request = json!({"limit":1});
        narrow.value = json!({"frames":[top]});
        let mut asm = narrow.clone();
        asm.seq += 1;
        asm.op = "memory.disassemble".into();
        asm.value = json!({"instructions":[{"address":"0x500","opcodes":"00","inst":"nop"}]});
        playback.observations = vec![full, narrow, asm];
        let mut context = inspection_context(&snapshot(&playback, &setup).unwrap(), &selection(1, None)).unwrap();
        assert!(matches!(read(&playback, &context, &m::InspectionQuery::Disassembly),
            Ok(m::InspectionData::Disassembly(rows)) if rows[0].frame_address));
        context.selection.image_id = Some("another-image".into());
        assert!(read(&playback, &context, &m::InspectionQuery::Disassembly).is_err());
        context.selection.image_id = None;
        playback.observations[1].request = json!({"limit":128});
        assert!(read(&playback, &context, &m::InspectionQuery::Disassembly).is_err());
        playback.observations[1].request = json!({"limit":1});
        playback.observations[1].value["frames"][0]["addr"] = "0x399".into();
        assert!(read(&playback, &context, &m::InspectionQuery::Disassembly).is_err());
        playback.observations[1].value["frames"][0]["addr"] = "0x358".into();
        playback.observations[0].context_id = Some("other-task".into());
        assert!(read(&playback, &context, &m::InspectionQuery::Disassembly).is_err());
        playback.observations[0].context_id = None;
        playback.observations[0].core_id = Some("cpu-b".into());
        assert!(read(&playback, &context, &m::InspectionQuery::Disassembly).is_err());
    }

    #[test]
    fn system_registers_follow_the_recorded_core_across_stack_frames() {
        let (setup, mut playback) = fixture();
        let snapshot = snapshot(&playback, &setup).unwrap();
        let context = inspection_context(&snapshot, &selection(2, None)).unwrap();
        let query = m::InspectionQuery::SystemRegisters;
        let mut bank = observation("cpu-a", 0, None, "");
        bank.op = "registers.system".into();
        bank.value = json!({"profile":"armv7-m","core":"Cortex-M4","security":false,"fpu":true,
            "registers":[{"group":"Fault status","name":"CFSR","address":0xe000ed28u32,"value":512}]});
        playback.observations.push(bank);
        let m::InspectionData::SystemRegisters(result) = read(&playback, &context, &query).unwrap() else {
            panic!("expected recorded system register data");
        };
        assert_eq!(result.registers[0].value, 512);
        let duplicate = playback.observations[0].value["registers"][0].clone();
        playback.observations[0].value["registers"].as_array_mut().unwrap().push(duplicate);
        assert!(read(&playback, &context, &query).is_err());
        playback.observations[0].value["registers"].as_array_mut().unwrap().truncate(1);
        playback.observations[0].core_id = Some("cpu-b".into());
        assert!(read(&playback, &context, &query).is_err());
    }

    #[test]
    fn recorded_fields_belong_to_the_observed_core_frame_and_context() {
        let (setup, mut playback) = fixture();
        let mut row = observation("cpu-a", 1, Some("task"), "");
        row.op = "registers.read".into();
        row.value = json!({"registers":[{"number":"25","name":"xpsr","value":"0x69000000",
            "fields":[{"name":"V","low":28,"bits":1,"value":0,"text":"Overflow flag"}]}]});
        playback.observations.push(row);
        let snapshot = snapshot(&playback, &setup).unwrap();
        let context = inspection_context(&snapshot, &selection(1, Some("task"))).unwrap();
        let query = m::InspectionQuery::Registers;
        let m::InspectionData::Registers(rows) = read(&playback, &context, &query).unwrap()
            else { panic!("expected registers") };
        assert_eq!(rows[0].fields[0].text, "Overflow flag");
        playback.observations[0].context_id = None;
        assert!(read(&playback, &context, &query).is_err());
    }

    #[test]
    fn stale_expansion_and_ambiguous_frame_registers_are_unavailable() {
        let (setup, mut playback) = fixture();
        let original = snapshot(&playback, &setup).unwrap();
        let context = inspection_context(&original, &selection(0, None)).unwrap();
        playback.cores[0].core.stop_id += 1;
        assert!(!context_current(
            &snapshot(&playback, &setup).unwrap(),
            &context
        ));
        let mut stop = playback.cores[0].clone();
        stop.core.stopped.as_mut().unwrap().reason = "frame_selection".into();
        stop.core.stopped.as_mut().unwrap().level = Some("3".into());
        playback.halted.push(recording::Snapshot {
            schema_version: 1,
            recording: playback.recording.clone(),
            stop,
            stack: Default::default(),
            fault: Default::default(),
            scan_complete: true,
            warnings: vec![],
            registers: recording::Observation {
                status: recording::Availability::Captured,
                value: Some(
                    decode(
                        &json!({"registers":[{"number":"0","name":"r0","value":"wrong frame"}]}),
                    )
                    .unwrap(),
                ),
                ..Default::default()
            },
        });
        assert!(matches!(
            inspection(
                &playback,
                &snapshot(&playback, &setup).unwrap(),
                selection(0, None),
                &m::InspectionQuery::Registers
            )
            .status(),
            m::PanelStatus::Unavailable(_)
        ));
    }
    #[test]
    fn recorded_itm_and_pc_samples_use_the_live_journals() {
        let (setup, mut playback) = fixture();
        playback.samples.push(decode(&json!({"seq":5,"elapsed_ns":"500000","op":"capture","core_id":"cpu-a","request":null,"value":{
            "sequence":1,"session_id":"session","core_id":"cpu-a","state_revision":4,"source_revision":1,"elf":"image.elf","core_state":"running","provenance":"firmware-generated","clock":"trace","host_begin_us":10,"host_end_us":20,"atomic":false,"values":[{"entry_index":0,"interval_ms":10,"host_begin_us":10,"host_end_us":20,"address":"0x20000000","length":4,"contents":"2a000000","symbol":{"name":"counter","image_id":"recorded-image","byte_size":4,"scalar_type":"u32"},"scalar":{"value":42.0,"type":"u32"},"read_effects":"none-described"}],
            "itm":{"port":0,"t_us":20,"text":"hello\n","attribution":{"image_id":"recorded-image","candidates":[],"outcome":"unique","security_state":"unknown"}},
            "profile":{"total":3,"sleep":0,"native_reads_per_second":0,"pcs":[{"pc":"0x8000","count":3,"image_id":"recorded-image","function":"main"}],"source":"dwt","statistical":true,"support_observed":true}
        }})).unwrap());
        let snapshot = snapshot(&playback, &setup).unwrap();
        assert!(
            snapshot
                .events
                .rows()
                .any(|row| row.kind == crate::EventKind::Itm
                    && row.detail == "hello"
                    && row.received_us == 500)
        );
        assert_eq!(snapshot.pc_profiles.rows().count(), 1);
        let row = &snapshot.live_watches[&"application".into()].rows[0];
        assert_eq!(row.intent.image, "recorded-image");
        assert_eq!(
            row.value
                .as_ref()
                .unwrap()
                .value
                .scalar
                .as_ref()
                .unwrap()
                .value,
            42.
        );
    }
}
