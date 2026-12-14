// SPDX-License-Identifier: GPL-3.0-or-later
//! Decode at a request-local frame, without changing GDB's selected frame.
use crate::reads::{ReadReply, converted};
use bkpt_client::{operations as op, protocol::operations as a, *};
use bkpt_debug_model as m;

fn invalid(message: &str) -> Error {
    Error {
        code: "disassembly".into(),
        message: message.into(),
        outcome: Outcome::Rejected,
        remote: None,
    }
}

pub(crate) async fn read(
    client: Client,
    request: &m::InspectionRequest,
    options: CallOptions,
) -> Result<ReadReply> {
    let stack = client
        .call::<op::Stack>(
            a::Stack {
                limit: request.context.selection.frame + 1,
            },
            options.clone(),
        )
        .await?;
    if stack.session_id.as_deref() != Some(&request.context.session_id)
        || stack.scope.as_ref().map(|s| (&s.core_id, &s.context_id))
            != options.scope.as_ref().map(|s| (&s.core_id, &s.context_id))
        || stack.state_revision != Some(request.context.state_revision)
        || stack.stop_id != Some(request.context.stop_id)
    {
        return Err(invalid(
            "The core changed while locating this frame; refresh disassembly",
        ));
    }
    let frame = stack
        .result
        .frames
        .iter()
        .find(|f| f.level.parse::<u32>().ok() == Some(request.context.selection.frame))
        .ok_or_else(|| invalid("The selected frame is no longer available"))?;
    if request.context.selection.image_id.as_ref().zip(frame.image_id.as_ref())
        .is_some_and(|(selected, observed)| selected.0 != *observed) {
        return Err(invalid("The selected stack frame belongs to a different image"));
    }
    let address = frame.addr.trim();
    let start = u64::from_str_radix(address.trim_start_matches("0x"), 16)
        .map_err(|_| invalid("Toolkit returned an invalid frame address"))?;
    crate::capabilities::address_range("memory.disassemble", start, 257)
        .map_err(|reason| invalid(&reason))?;
    let end = start
        .checked_add(256)
        .ok_or_else(|| invalid("Disassembly address range overflowed"))?;
    let mut reply = client
        .call::<op::Disassemble>(
            a::Disassemble {
                start: format!("0x{start:x}"),
                end: format!("0x{end:x}"),
            },
            options.clone(),
        )
        .await?;
    // GDB's offset gives an instruction-aligned function start on every backend.
    // Expand once, off the UI thread, so source bands can cover whole functions.
    if let Some(function_start) = reply
        .result
        .instructions
        .first()
        .and_then(|instruction| function_window_start(start, &instruction.address, instruction.offset.as_deref()?))
    {
        if let Some(end) = function_start.checked_add(4096) {
            if crate::capabilities::address_range("memory.disassemble", function_start, 4097)
                .is_ok()
            {
                match client
                    .call::<op::Disassemble>(
                        a::Disassemble {
                            start: format!("0x{function_start:x}"),
                            end: format!("0x{end:x}"),
                        },
                        options,
                    )
                    .await
                {
                    Ok(expanded) => reply = expanded,
                    Err(error) => log::debug!(
                        "Function disassembly expansion unavailable: {error}; retaining the frame range"
                    ),
                }
            }
        }
    }
    let data = m::InspectionData::Disassembly(
        reply
            .result
            .instructions
            .iter()
            .map(|i| m::Instruction {
                address: i.address.clone(),
                function: i.function.clone(),
                function_offset: i.offset.as_deref().and_then(parse_offset),
                frame_address: u64::from_str_radix(i.address.trim_start_matches("0x"), 16).ok()
                    == Some(start),
                opcodes: i.opcodes.clone(),
                text: i.inst.clone(),
                source: i
                    .file
                    .as_ref()
                    .zip(i.line)
                    .map(|(path, line)| m::SourceLocation {
                        path: path.clone(),
                        line,
                    }),
            })
            .collect(),
    );
    Ok(converted(reply, None, data))
}

fn parse_offset(value: &str) -> Option<u64> {
    value.strip_prefix("0x").map_or_else(
        || value.parse().ok(),
        |hex| u64::from_str_radix(hex, 16).ok(),
    )
}

fn function_window_start(frame: u64, first_address: &str, offset: &str) -> Option<u64> {
    let first = u64::from_str_radix(first_address.trim_start_matches("0x").trim_start_matches("0X"), 16).ok()?;
    let start = first.checked_sub(parse_offset(offset)?)?;
    (frame.checked_sub(start)? < 4096).then_some(start)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn function_offsets_preserve_wide_addresses_and_reject_negative_offsets() {
        assert_eq!(parse_offset("4294967296"), Some(0x1_0000_0000));
        assert_eq!(parse_offset("0x100"), Some(256));
        assert_eq!(parse_offset("-2"), None);
    }
    #[test]
    fn expansion_uses_the_returned_instruction_address_and_keeps_the_frame_in_bounds() {
        assert_eq!(function_window_start(0x1004, "0x1002", "2"), Some(0x1000));
        assert_eq!(function_window_start(0x3000, "0x1002", "2"), None);
        assert_eq!(function_window_start(0x1000, "0x1002", "8192"), None);
        assert_eq!(function_window_start(0x1000, "invalid", "2"), None);
    }
}
