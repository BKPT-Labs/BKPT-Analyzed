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
    if request
        .context
        .selection
        .image_id
        .as_ref()
        .zip(frame.image_id.as_ref())
        .is_some_and(|(selected, observed)| selected.0 != *observed)
    {
        return Err(invalid(
            "The selected stack frame belongs to a different image",
        ));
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
    if let Some(function_start) = reply.result.instructions.first().and_then(|instruction| {
        function_window_start(start, &instruction.address, instruction.offset.as_deref()?)
    }) {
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
            .map(|row| instruction(row, Some(start)))
            .collect(),
    );
    Ok(converted(reply, None, data))
}

fn instruction(i: &protocol::results::Instruction, frame: Option<u64>) -> m::Instruction {
    m::Instruction {
        address: i.address.clone(),
        function: i.function.clone(),
        function_offset: i.offset.as_deref().and_then(parse_offset),
        frame_address: u64::from_str_radix(i.address.trim_start_matches("0x"), 16)
            .ok()
            .is_some_and(|address| frame == Some(address)),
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
    }
}

#[derive(Clone, Debug)]
pub struct CompiledCode {
    pub elf: std::path::PathBuf,
    pub identity: String,
    pub ranges: std::sync::Arc<Vec<(u64, u64)>>,
}

pub type CodeReply = std::result::Result<(Vec<m::Instruction>, bool), String>;

fn validate_page(
    ranges: &[(u64, u64)],
    instructions: &[protocol::results::Instruction],
) -> Option<u64> {
    let mut rows = instructions.iter();
    let mut next = 0;
    for &(start, end) in ranges {
        if next > start {
            return None;
        }
        next = start;
        while next < end {
            let row = rows.next()?;
            if u64::from_str_radix(row.address.strip_prefix("0x")?, 16).ok()? != next {
                return None;
            }
            next = next_address(row)?;
        }
    }
    rows.next().is_none().then_some(next)
}

fn page_ranges(ranges: &[(u64, u64)], cursor: u64, mut remaining: u64) -> Vec<(u64, u64)> {
    let first = ranges.partition_point(|(_, end)| *end <= cursor);
    let mut page = Vec::new();
    for &(start, end) in ranges[first..].iter().take(32) {
        let start = start.max(cursor);
        let end = end.min(start.saturating_add(remaining));
        page.push((start, end));
        remaining -= end - start;
        if remaining == 0 {
            break;
        }
    }
    page
}

fn next_address(last: &protocol::results::Instruction) -> Option<u64> {
    let start = u64::from_str_radix(last.address.strip_prefix("0x")?, 16).ok()?;
    let mut digits = last
        .opcodes
        .bytes()
        .filter(|byte| !byte.is_ascii_whitespace());
    let count = digits.clone().count();
    if count == 0 || count % 2 != 0 || !digits.all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    start.checked_add((count / 2) as u64)
}

pub(crate) async fn offline(
    client: Client,
    code: CompiledCode,
    reply: &tokio::sync::mpsc::Sender<CodeReply>,
) -> std::result::Result<(), String> {
    use protocol::inspection::{ElfDisassemble, ElfRange};
    let elf = crate::launch::tool_path(&code.elf);
    let mut cursor = 0;
    let mut page_bytes = 4096;
    let mut instructions = Vec::new();
    // Publish the first page promptly. Grow later batches geometrically so
    // regrouping and mapping on the UI thread stay linear across the file.
    let mut published = 0;
    while !reply.is_closed() {
        let spans = page_ranges(&code.ranges, cursor, page_bytes);
        if spans.is_empty() {
            return Err("No compiled instructions found.".into());
        }
        let ranges = spans
            .iter()
            .map(|(start, end)| ElfRange {
                start: format!("{start:#x}"),
                end: format!("{end:#x}"),
            })
            .collect();
        let result = client
            .call::<op::ElfDisassemble>(
                ElfDisassemble {
                    elf: elf.clone(),
                    ranges,
                },
                CallOptions {
                    timeout_ms: Some(30000),
                    ..Default::default()
                },
            )
            .await;
        let page = match result {
            Ok(reply) => reply.result,
            Err(error)
                if page_bytes > 1
                    && matches!(
                        error
                            .remote
                            .as_ref()
                            .and_then(|r| r.details.as_ref())
                            .and_then(|d| d["phase"].as_str()),
                        Some("disassembly_size" | "disassembly_budget")
                    ) =>
            {
                page_bytes /= 2;
                continue;
            }
            Err(error) => return Err(error.to_string()),
        };
        if page.elf_identity != code.identity {
            return Err("The ELF changed. Waiting for the new build index.".into());
        }
        // GDB completes the instruction straddling the end of a page.
        cursor = validate_page(&spans, &page.instructions)
            .ok_or("Toolkit returned an incomplete instruction range")?;
        instructions.extend(page.instructions.iter().map(|row| instruction(row, None)));
        let done = code.ranges.last().is_none_or(|(_, end)| cursor >= *end);
        if done || instructions.len() >= published {
            published += instructions.len();
            if reply
                .send(Ok((std::mem::take(&mut instructions), done)))
                .await
                .is_err()
                || done
            {
                break;
            }
        }
    }
    Ok(())
}

fn parse_offset(value: &str) -> Option<u64> {
    value.strip_prefix("0x").map_or_else(
        || value.parse().ok(),
        |hex| u64::from_str_radix(hex, 16).ok(),
    )
}

fn function_window_start(frame: u64, first_address: &str, offset: &str) -> Option<u64> {
    let first = u64::from_str_radix(
        first_address
            .trim_start_matches("0x")
            .trim_start_matches("0X"),
        16,
    )
    .ok()?;
    let start = first.checked_sub(parse_offset(offset)?)?;
    (frame.checked_sub(start)? < 4096).then_some(start)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pages_resume_on_instruction_boundaries_and_reject_missing_spans() {
        let spans: Vec<_> = (0..34).map(|i| (i * 8, i * 8 + 2)).collect();
        assert_eq!(page_ranges(&spans, 0, 4096), spans[..32]);
        assert_eq!(page_ranges(&spans, 250, 4096), spans[32..]);
        let row = |address: u64| protocol::results::Instruction {
            address: format!("{address:#x}"),
            opcodes: "00 f0 00 f8".into(),
            inst: "bl".into(),
            function: None,
            offset: None,
            line: None,
            file: None,
        };
        let spans = [(0, 4), (8, 20)];
        let first = page_ranges(&spans, 0, 7);
        assert_eq!(validate_page(&first, &[row(0), row(8)]), Some(12));
        assert_eq!(page_ranges(&spans, 12, 7), [(12, 19)]);
        assert_eq!(validate_page(&first, &[row(8)]), None);
        assert_eq!(validate_page(&first, &[row(0), row(16)]), None);
    }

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
