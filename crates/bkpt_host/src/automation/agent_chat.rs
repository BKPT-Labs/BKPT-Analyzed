// SPDX-License-Identifier: GPL-3.0-or-later

use crate::agent_bridge::{self, ChatHandle, StartAgent, StartRequest};
use acp_thread::{
    AgentThreadEntry, AssistantMessageChunk, PermissionOptions, ThreadStatus, ToolCall,
    ToolCallContent, ToolCallStatus,
};
use agent_settings::AgentProfileId;
use gpui::{App, AsyncWindowContext, Entity, WeakEntity};
use serde_json::{Value, json};
use workspace::Workspace;

const DEFAULT_MAX_CHARS: usize = 12_000;
/// Entries one reply reads; `next_after` continues from there.
const DEFAULT_ENTRY_LIMIT: usize = 64;
const MAX_ENTRY_LIMIT: usize = 512;

pub(super) fn handles(action: &str) -> bool {
    matches!(action, "agent-prompt" | "agent-thread")
}

pub(super) async fn automate(
    workspace: WeakEntity<Workspace>,
    request: Value,
    cx: &mut AsyncWindowContext,
) -> Result<Value, String> {
    match request["action"].as_str().unwrap_or_default() {
        "agent-prompt" => prompt(workspace, &request, cx).await,
        "agent-thread" => cx
            .update(|_, cx| {
                let workspace = live(&workspace)?;
                let handle = agent_bridge::active(&workspace, None, cx)?;
                thread_report(&handle, &request, cx)
            })
            .map_err(|error| error.to_string())?,
        _ => Err("Unknown agent action".into()),
    }
}

fn live(workspace: &WeakEntity<Workspace>) -> Result<Entity<Workspace>, String> {
    workspace.upgrade().ok_or_else(|| "Workspace closed".to_owned())
}

async fn prompt(
    workspace: WeakEntity<Workspace>,
    request: &Value,
    cx: &mut AsyncWindowContext,
) -> Result<Value, String> {
    let text = request["text"]
        .as_str()
        .filter(|text| !text.trim().is_empty())
        .ok_or("text required")?
        .to_owned();
    let profile = request["profile"]
        .as_str()
        .map(|profile| AgentProfileId(profile.into()));
    let new_thread = request["new_thread"].as_bool().unwrap_or(false);

    let handle = if new_thread {
        let started = cx
            .update(|window, cx| {
                let workspace = live(&workspace)?;
                let request = StartRequest { folder: None, title: None, profile, agent: StartAgent::Zed };
                agent_bridge::start(&workspace, request, window, cx)
            })
            .map_err(|error| error.to_string())??;
        let handle = started.await?;
        // Callers read the new thread with agent-thread, which reports the
        // thread the panel shows.
        cx.update(|window, cx| agent_bridge::reveal(&handle, window, cx))
            .map_err(|error| error.to_string())??;
        handle
    } else {
        cx.update(|_, cx| agent_bridge::active(&live(&workspace)?, profile, cx))
            .map_err(|error| error.to_string())??
    };

    let composer = request["composer"].as_bool().unwrap_or(false);
    cx.update(|window, cx| {
        let entry_index = if composer {
            agent_bridge::submit(&handle, &text, window, cx)?
        } else {
            agent_bridge::send(&handle, &[text], window, cx)?
        };
        Ok(json!({
            "sent": true,
            "thread_id": handle.thread_id.to_key_string(),
            "session_id": handle.session_id(cx),
            "entry_index": entry_index,
        }))
    })
    .map_err(|error| error.to_string())?
}

fn thread_report(handle: &ChatHandle, request: &Value, cx: &App) -> Result<Value, String> {
    let thread = handle.thread.read(cx);
    let (profile, model) = handle.profile_and_model(cx);
    let after = request["after"].as_u64().unwrap_or(0) as usize;
    let max_chars = request["max_chars"]
        .as_u64()
        .map_or(DEFAULT_MAX_CHARS, |max_chars| max_chars as usize);
    let limit = request["limit"]
        .as_u64()
        .map_or(DEFAULT_ENTRY_LIMIT, |limit| (limit as usize).clamp(1, MAX_ENTRY_LIMIT));

    let mut pending_permissions = Vec::new();
    let mut records = Vec::new();
    let mut next_after = None;
    for (index, entry) in thread.entries().iter().enumerate() {
        if let AgentThreadEntry::ToolCall(call) = entry
            && let Some(options) = call
                .authorization_id()
                .and_then(|request_id| thread.permission_request(request_id))
                .and_then(|request| request.legacy_options())
        {
            pending_permissions.push(json!({
                "entry": index,
                "title": call.label.read(cx).source().to_string(),
                "tool": tool_name(call),
                "options": permission_options(options),
            }));
        }
        if index >= after {
            if records.len() < limit {
                records.push(entry_record(index, entry, max_chars, cx));
            } else if next_after.is_none() {
                next_after = Some(index);
            }
        }
    }

    let error = handle.error(cx);
    let status = match thread.status() {
        ThreadStatus::Idle if error.is_some() => "error",
        ThreadStatus::Idle => "idle",
        _ if !pending_permissions.is_empty() => "waiting_for_permission",
        _ => "generating",
    };
    let (entries, truncated) = bounded_entries(records, max_chars);
    Ok(json!({
        "title": thread.title().map(|title| title.to_string()),
        "profile": profile,
        "model": model,
        "status": status,
        "error": error,
        "entry_count": thread.entries().len(),
        "entries": entries,
        "truncated": truncated,
        "next_after": next_after,
        "pending_permissions": pending_permissions,
    }))
}

fn permission_options(options: &PermissionOptions) -> Vec<Value> {
    match options {
        PermissionOptions::Flat(options) => options
            .iter()
            .map(|option| describe_option(&option.option_id.0, &option.name, &option.kind))
            .collect(),
        PermissionOptions::Dropdown(choices)
        | PermissionOptions::DropdownWithPatterns { choices, .. } => choices
            .iter()
            .flat_map(|choice| {
                [&choice.allow, &choice.deny].map(|option| {
                    describe_option(&option.option_id.0, &option.name, &option.kind)
                })
            })
            .collect(),
    }
}

fn describe_option(id: &str, label: &str, kind: &impl serde::Serialize) -> Value {
    json!({
        "id": id,
        "label": label,
        "kind": serde_json::to_value(kind).unwrap_or(Value::Null),
    })
}

fn tool_name(call: &ToolCall) -> Option<String> {
    call.tool_name
        .as_ref()
        .or(call.name.as_ref())
        .map(|name| name.to_string())
}

fn tool_status(status: ToolCallStatus) -> &'static str {
    match status {
        ToolCallStatus::Pending => "pending",
        ToolCallStatus::WaitingForConfirmation => "waiting_for_confirmation",
        ToolCallStatus::InProgress => "in_progress",
        ToolCallStatus::Paused => "paused",
        ToolCallStatus::Completed => "completed",
        ToolCallStatus::Failed => "failed",
        ToolCallStatus::Rejected => "rejected",
        ToolCallStatus::Canceled => "cancelled",
    }
}

struct EntryRecord {
    fields: serde_json::Map<String, Value>,
    /// At most the reply's whole budget: no entry can keep more.
    text: String,
    /// The length of `text`, in characters: the whole text's when `complete`.
    chars: usize,
    /// Reading stopped before the end of the entry's text.
    complete: bool,
}

/// Text read only up to a limit. Reading stops there, so a long message or
/// a multi-megabyte tool result costs no more than the part that is kept.
struct BoundedText {
    text: String,
    room: usize,
    chars: usize,
    complete: bool,
}

impl BoundedText {
    fn new(limit: usize) -> Self {
        Self { text: String::new(), room: limit, chars: 0, complete: true }
    }

    fn push(&mut self, piece: &str) {
        if !self.complete {
            return;
        }
        for character in piece.chars() {
            if self.room == 0 {
                self.complete = false;
                return;
            }
            self.text.push(character);
            self.room -= 1;
            self.chars += 1;
        }
    }

    /// The blocks of one message as `MessageContent::to_markdown` joins them.
    fn push_blocks(&mut self, content: &acp_thread::MessageContent, cx: &App) {
        let mut first = true;
        for block in content.blocks() {
            let piece = block.to_markdown(cx);
            if piece.is_empty() {
                continue;
            }
            if !first {
                self.push("\n\n");
            }
            first = false;
            self.push(piece);
            if !self.complete {
                return;
            }
        }
    }

    /// A JSON value serialized only as far as the limit.
    fn push_value(&mut self, value: &Value) {
        // Serializing stops with an error once the text is full: that is the cut.
        if std::fmt::Write::write_fmt(self, format_args!("{value}")).is_err() {
            self.complete = false;
        }
    }
}

impl std::fmt::Write for BoundedText {
    fn write_str(&mut self, piece: &str) -> std::fmt::Result {
        self.push(piece);
        if self.complete { Ok(()) } else { Err(std::fmt::Error) }
    }
}

/// One entry of the reply. Its text is read only up to `max_chars`, so a
/// long entry is never rendered or copied whole while the reply is built.
fn entry_record(index: usize, entry: &AgentThreadEntry, max_chars: usize, cx: &App) -> EntryRecord {
    let mut fields = serde_json::Map::new();
    fields.insert("index".into(), json!(index));
    let mut text = BoundedText::new(max_chars);
    let kind = match entry {
        AgentThreadEntry::UserMessage(message) => {
            text.push_blocks(&message.content, cx);
            "user"
        }
        AgentThreadEntry::AssistantMessage(message) => {
            for (position, chunk) in message.chunks.iter().enumerate() {
                if !text.complete {
                    break;
                }
                if position > 0 {
                    text.push("\n\n");
                }
                match chunk {
                    AssistantMessageChunk::Message { block, .. } => text.push_blocks(block, cx),
                    AssistantMessageChunk::Thought { block, .. } => {
                        text.push("<thinking>\n");
                        text.push_blocks(block, cx);
                        text.push("\n</thinking>");
                    }
                }
            }
            "assistant"
        }
        AgentThreadEntry::ToolCall(call) => {
            fields.insert("tool".into(), json!(tool_name(call)));
            fields.insert(
                "title".into(),
                json!(call.label.read(cx).source().to_string()),
            );
            fields.insert("status".into(), json!(tool_status(call.status())));
            for (position, content) in call.content().iter().enumerate() {
                if !text.complete {
                    break;
                }
                if position > 0 {
                    text.push("\n\n");
                }
                match content {
                    ToolCallContent::ContentBlock { block, .. } => text.push(block.to_markdown(cx)),
                    ToolCallContent::Other { markdown, .. } => text.push(markdown.read(cx).source()),
                    other => text.push(&other.to_markdown(cx)),
                }
            }
            if text.complete
                && text.text.trim().is_empty()
                && let Some(output) = &call.raw_output
            {
                text = BoundedText::new(max_chars);
                text.push_value(output);
            }
            "tool"
        }
        AgentThreadEntry::SessionMessage(_) => {
            text.push(&entry.to_markdown(cx));
            "session"
        }
        AgentThreadEntry::Elicitation(_) => {
            text.push(&entry.to_markdown(cx));
            "elicitation"
        }
        AgentThreadEntry::ContextCompaction(_) => {
            text.push(&entry.to_markdown(cx));
            "compaction"
        }
    };
    fields.insert("kind".into(), json!(kind));
    EntryRecord { fields, text: text.text, chars: text.chars, complete: text.complete }
}

/// Fits the entries' text into `max_chars` characters in total. Short texts
/// stay whole and long ones share what remains equally, each keeping its
/// beginning.
fn bounded_entries(records: Vec<EntryRecord>, max_chars: usize) -> (Vec<Value>, bool) {
    let lengths: Vec<usize> = records.iter().map(|record| record.chars).collect();
    let mut order: Vec<usize> = (0..records.len()).collect();
    order.sort_by_key(|&position| lengths.get(position).copied().unwrap_or(0));
    let mut allowances = vec![0; records.len()];
    let mut remaining = max_chars;
    for (handled, &position) in order.iter().enumerate() {
        let share = remaining / (order.len() - handled);
        let length = lengths.get(position).copied().unwrap_or(0);
        let allowance = length.min(share);
        if let Some(slot) = allowances.get_mut(position) {
            *slot = allowance;
        }
        remaining -= allowance;
    }

    let mut any_truncated = false;
    let entries = records
        .into_iter()
        .zip(allowances)
        .zip(lengths)
        .map(|((record, allowance), length)| {
            let mut fields = record.fields;
            if allowance < length || !record.complete {
                any_truncated = true;
                fields.insert(
                    "text".into(),
                    json!(record.text.chars().take(allowance).collect::<String>()),
                );
                fields.insert("truncated".into(), json!(true));
                // An entry read only in part has no known whole length.
                if record.complete {
                    fields.insert("chars".into(), json!(length));
                }
            } else {
                fields.insert("text".into(), json!(record.text));
            }
            Value::Object(fields)
        })
        .collect();
    (entries, any_truncated)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(index: usize, text: &str) -> EntryRecord {
        let mut fields = serde_json::Map::new();
        fields.insert("index".into(), json!(index));
        fields.insert("kind".into(), json!("assistant"));
        EntryRecord {
            fields,
            text: text.to_owned(),
            chars: text.chars().count(),
            complete: true,
        }
    }

    #[test]
    fn a_huge_tool_result_is_read_only_as_far_as_the_reply_keeps() {
        let huge = json!({"output": "x".repeat(4 * 1024 * 1024)});
        let mut text = BoundedText::new(16);
        text.push_value(&huge);
        assert!(!text.complete);
        assert_eq!(text.text, "{\"output\":\"xxxxx");
        assert!(text.text.capacity() < 1024, "nothing past the limit was copied");

        let mut text = BoundedText::new(4);
        text.push(&"\u{e9}".repeat(1_000_000));
        text.push("never read");
        assert_eq!((text.text.as_str(), text.chars, text.complete), ("\u{e9}\u{e9}\u{e9}\u{e9}", 4, false));

        // A record read in part is marked cut without claiming a whole length.
        let record = EntryRecord {
            fields: serde_json::Map::new(),
            text: "xxxx".into(),
            chars: 4,
            complete: false,
        };
        let (entries, truncated) = bounded_entries(vec![record], 16);
        assert!(truncated);
        assert_eq!(entries[0]["text"], "xxxx");
        assert_eq!(entries[0]["truncated"], true);
        assert!(entries[0].get("chars").is_none());
    }

    #[test]
    fn entries_within_budget_stay_whole() {
        let (entries, truncated) = bounded_entries(vec![record(0, "hi"), record(1, "there")], 100);
        assert!(!truncated);
        assert_eq!(entries[0]["text"], "hi");
        assert_eq!(entries[1]["text"], "there");
        assert!(entries[1].get("truncated").is_none());
    }

    #[test]
    fn long_entries_share_the_budget_and_short_ones_stay_whole() {
        let long = "x".repeat(100);
        let (entries, truncated) = bounded_entries(
            vec![record(0, &long), record(1, "short"), record(2, &long)],
            45,
        );
        assert!(truncated);
        assert_eq!(entries[1]["text"], "short");
        assert_eq!(entries[0]["text"].as_str().map(str::len), Some(20));
        assert_eq!(entries[2]["text"].as_str().map(str::len), Some(20));
        assert_eq!(entries[0]["truncated"], true);
        assert_eq!(entries[0]["chars"], 100);
        assert_eq!(entries[1]["index"], 1);
    }

    #[test]
    fn truncation_respects_character_boundaries() {
        let (entries, truncated) = bounded_entries(vec![record(0, "\u{e9}\u{e9}\u{e9}")], 2);
        assert!(truncated);
        assert_eq!(entries[0]["text"], "\u{e9}\u{e9}");
    }
}
