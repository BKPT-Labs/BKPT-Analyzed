// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use crate::{ValueAction, ValueOutcome, ValueRequest};

impl Worker {
    pub(super) fn value_action(&mut self, request: ValueRequest) {
        if let Err(reason) = self.start_value(&request) {
            self.state.view.value_outcome = Some(ValueOutcome {
                ticket: request.ticket,
                role: request.context.selection.core_role.clone(),
                changed: false,
                values_changed: false,
                result: Err(reason),
            });
        }
    }
    fn start_value(&mut self, request: &ValueRequest) -> std::result::Result<(), String> {
        self.can_read()?;
        let role = &request.context.selection.core_role;
        self.can_read_core(role)?;
        if !crate::value_actions::current(&request.context, self.state.model.connection()) {
            return Err("This value belongs to an earlier stop; inspect it again".into());
        }
        if request.context.selection.saved_context.is_some() {
            return Err("Saved task values are read-only".into());
        }
        let operation = match request.action {
            ValueAction::Write(_) => "expression.write",
            ValueAction::WriteByte { .. } => "memory.write",
            ValueAction::Watch(_) => "watchpoint.add",
            ValueAction::RemoveWatch(_) => "watchpoint.remove",
        };
        self.state.require_operation(role, operation)?;
        let client = self.client()?;
        let options = self.scoped(role)?;
        let request = request.clone();
        self.state.view.busy = Some("Updating selected value".into());
        self.state.view.value_outcome = None;
        self.tasks.spawn(async move {
            let result = apply(client, &request, options).await;
            Job::Value(request, result)
        });
        Ok(())
    }
    pub(super) fn finish_value(&mut self, request: ValueRequest, result: Result<(u64, String)>) {
        self.state.view.busy = None;
        self.state.view.completed_actions = self.state.view.completed_actions.saturating_add(1);
        if matches!(
            request.action,
            ValueAction::Write(_) | ValueAction::WriteByte { .. }
        ) && result.is_ok()
        {
            let effects = self.state.model.invalidate_reads(
                Some(&request.context.selection.core_role),
                "Value changed; read again",
            );
            self.effects(effects);
        } else if result.is_ok() {
            self.breakpoints_changed(&request.context.selection.core_role);
        }
        if let Err(e) = &result {
            self.state.view.record_error(e.to_string());
            if e.outcome == Outcome::Unknown {
                let role = &request.context.selection.core_role;
                let reason = "The value action's outcome is unknown; refresh session status before controlling this core";
                self.state.execution.needs_refresh.insert(role.clone());
                self.state
                    .execution
                    .errors
                    .insert(role.clone(), reason.into());
                self.state.view.record_error(format!("{e}. {reason}"));
                let effects = self.state.model.invalidate_reads(Some(role), reason);
                self.effects(effects);
            }
        }
        self.state.view.value_outcome = Some(ValueOutcome {
            ticket: request.ticket,
            role: request.context.selection.core_role,
            changed: result.is_ok(),
            values_changed: result.is_ok()
                && matches!(
                    request.action,
                    ValueAction::Write(_) | ValueAction::WriteByte { .. }
                ),
            result: result.map(|(_, text)| text).map_err(|e| e.to_string()),
        });
    }
}

async fn apply(
    client: Client,
    request: &ValueRequest,
    options: CallOptions,
) -> Result<(u64, String)> {
    let selection = &request.context.selection;
    match &request.action {
        ValueAction::Write(value) => {
            let reply = client
                .call::<op::ExpressionWrite>(
                    a::ExpressionWrite {
                        frame: Some(selection.frame),
                        image_id: selection.image_id.as_ref().map(|i| i.0.clone()),
                        expression: request.expression.clone(),
                        value: value.clone(),
                    },
                    options,
                )
                .await?;
            Ok((reply.event_sequence, reply.result.value))
        }
        ValueAction::WriteByte {
            address,
            value,
            bit,
            allow_side_effects,
        } => {
            if !*allow_side_effects {
                return Err(invalid(
                    "Enable raw reads before writing and verifying a byte".into(),
                ));
            }
            let address_text = format!("0x{address:x}");
            let value = if let Some(bit) = *bit {
                if bit > 7 || *value > 1 {
                    return Err(invalid("Invalid bit value".into()));
                }
                let read = client
                    .call::<op::Memory>(
                        a::Memory {
                            address: address_text.clone(),
                            length: 1,
                            allow_side_effects: *allow_side_effects,
                        },
                        options.clone(),
                    )
                    .await?;
                let block = read.result.memory.first().filter(|b| {
                    read.result.memory.len() == 1
                        && crate::parse_address(&b.begin) == Some(u64::from(*address))
                        && b.contents.len() == 2
                });
                let byte = block
                    .and_then(|b| u8::from_str_radix(&b.contents, 16).ok())
                    .ok_or_else(|| {
                        invalid("Cannot read this byte to preserve its other bits".into())
                    })?;
                if read.stop_id != Some(request.context.stop_id)
                    || read.state_revision != Some(request.context.state_revision)
                    || read.session_id.as_ref() != Some(&request.context.session_id)
                    || read
                        .scope
                        .as_ref()
                        .is_none_or(|s| s.core_id != request.context.endpoint)
                {
                    return Err(invalid("The target changed during the bit edit".into()));
                }
                (byte & !(1 << bit)) | (*value << bit)
            } else {
                *value
            };
            let reply = client
                .call::<op::MemoryWrite>(
                    a::MemoryWrite {
                        address: address_text.clone(),
                        data: format!("{value:02x}"),
                    },
                    options,
                )
                .await?;
            if reply.result.address != *address
                || reply.result.length != 1
                || reply.session_id.as_ref() != Some(&request.context.session_id)
                || reply
                    .scope
                    .as_ref()
                    .is_none_or(|s| s.core_id != request.context.endpoint || s.context_id.is_some())
            {
                return Err(bkpt_client::Error {
                    code: "memory_write_unverified".into(),
                    message: "The target did not confirm the byte write".into(),
                    outcome: Outcome::Unknown,
                    remote: None,
                });
            }
            let message = if reply.result.verified {
                format!("Wrote {value:02X} at {address_text}")
            } else {
                let actual = reply
                    .result
                    .memory
                    .first()
                    .map_or("unavailable", |block| block.contents.as_str());
                format!("Wrote {value:02X} at {address_text}. Readback: {actual}")
            };
            Ok((reply.event_sequence, message))
        }
        ValueAction::Watch(access) => {
            let resolved = client
                .call::<op::MemoryResolve>(
                    p::inspection::ResolveAddress {
                        expression: request.expression.clone(),
                        frame: Some(selection.frame),
                        image_id: selection.image_id.as_ref().map(|i| i.0.clone()),
                        mode: p::inspection::AddressMode::Address,
                    },
                    options.clone(),
                )
                .await?;
            if resolved.result.inspection.as_ref().is_none_or(|frame| {
                frame.frame != selection.frame
                    || frame.source_revision != request.context.source_revision
            }) || resolved.result.source_revision != request.context.source_revision
                || resolved.result.image_id.as_ref().is_some_and(|id| {
                    selection
                        .image_id
                        .as_ref()
                        .is_some_and(|wanted| wanted.0 != *id)
                })
            {
                return Err(invalid(
                    "The resolved address does not match this frame and image; inspect again"
                        .into(),
                ));
            }
            let size = resolved.result.size.unwrap_or(0);
            if ![1, 2, 4, 8, 16, 32].contains(&size) {
                return Err(invalid(
                    "Choose a field or element of 1, 2, 4, 8, 16 or 32 bytes".into(),
                ));
            }
            let access = serde_json::from_value(serde_json::Value::String(access.clone()))
                .map_err(|e| invalid(e.to_string()))?;
            let reply = client
                .call::<op::WatchpointAdd>(
                    a::Watchpoint {
                        address: format!("0x{:x}", resolved.result.address),
                        size,
                        access,
                        allow_side_effects: true,
                    },
                    options,
                )
                .await?;
            Ok((reply.event_sequence, reply.result.watchpoint.number))
        }
        ValueAction::RemoveWatch(number) => {
            let reply = client
                .call::<op::WatchpointRemove>(
                    a::Number {
                        number: number.clone(),
                    },
                    options,
                )
                .await?;
            Ok((reply.event_sequence, "Removed".into()))
        }
    }
}

fn invalid(message: String) -> bkpt_client::Error {
    bkpt_client::Error {
        code: "bad_arguments".into(),
        message,
        outcome: bkpt_client::Outcome::NotSent,
        remote: None,
    }
}
