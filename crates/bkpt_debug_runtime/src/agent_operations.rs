// SPDX-License-Identifier: GPL-3.0-or-later
use crate::{Command, ControlFence, Runtime, Snapshot, agent_policy::Family};
use bkpt_client::{Reply, protocol::results as r};
use bkpt_debug_model as m;
use serde::Serialize;
use serde_json::{Value, json};
use tokio::sync::oneshot;

pub struct AgentOperationRequest {
    pub(crate) conversation: String,
    pub(crate) fence: ControlFence,
    pub(crate) role: Option<m::config::CoreRole>,
    pub(crate) context_id: Option<String>,
    pub(crate) name: String,
    pub(crate) arguments: Value,
    pub(crate) reply: oneshot::Sender<Result<AgentObservation, String>>,
}

/// Metadata from a scope-checked success reply, even if reconciliation subsequently fails.
/// The receive order and event watermark belong to the connection, not a target clock.
#[derive(Clone, Copy, Debug, Serialize)]
pub struct AgentReplyEvidence {
    pub receive_order: u64,
    pub event_watermark: u64,
    pub state_revision: Option<u64>,
    pub stop_id: Option<u64>,
}

#[derive(Clone, Debug, Serialize)]
pub struct AgentObservation {
    pub id: u64,
    pub conversation: String,
    pub operation: String,
    pub arguments: Value,
    pub epoch: u64,
    pub session: Option<String>,
    pub core: Option<m::config::CoreRole>,
    pub endpoint: Option<String>,
    pub context_id: Option<String>,
    pub engine_reply: Option<AgentReplyEvidence>,
    pub stop_id: Option<u64>,
    pub state_revision: Option<u64>,
    pub source_revision: Option<u64>,
    pub image_id: Option<String>,
    pub frame: u32,
    pub source: Option<m::SourceLocation>,
    pub outcome: String,
    pub data: Value,
    #[serde(skip)]
    pub encoded: std::sync::Arc<str>,
}

#[derive(Clone, Debug, Serialize)]
pub struct AgentContext {
    pub conversation: String,
    pub role: m::config::CoreRole,
    pub context_id: String,
    pub halt: crate::RtosHalt,
    pub label: Option<String>,
}

impl Runtime {
    pub fn agent_execute_at(
        &self,
        conversation: String,
        role: m::config::CoreRole,
        name: String,
        arguments: Value,
        approved: &Snapshot,
    ) -> Result<oneshot::Receiver<Result<AgentObservation, String>>, String> {
        self.agent_execute_scoped_at(conversation, Some(role), None, name, arguments, approved)
    }

    pub fn agent_execute_scoped_at(
        &self,
        conversation: String,
        role: Option<m::config::CoreRole>,
        context_id: Option<String>,
        name: String,
        arguments: Value,
        approved: &Snapshot,
    ) -> Result<oneshot::Receiver<Result<AgentObservation, String>>, String> {
        let contract = approved
            .agent_policy
            .get(&name)
            .ok_or("unknown_operation: Describe the operation first")?
            .as_ref()
            .map_err(Clone::clone)?;
        if !contract.offline() && !approved.control.owned_by(&conversation) {
            return Err("not_owner: Request human control first".into());
        }
        if self.revocations.borrow().generation != approved.control.revocation {
            return Err("stale_grant: Control was revoked".into());
        }
        if serde_json::to_vec(&arguments)
            .map_err(|error| error.to_string())?
            .len()
            > 8192
        {
            return Err("Arguments exceed 8 KiB".into());
        }
        let (reply, result) = oneshot::channel();
        self.send(Command::AgentExecute(AgentOperationRequest {
            conversation,
            fence: ControlFence::capture(approved),
            role,
            context_id,
            name,
            arguments,
            reply,
        }))?;
        Ok(result)
    }
}

pub(crate) enum Reduced {
    Read,
    Run(r::RunResult),
    Group(r::GroupResult),
    Frame(r::FrameSelection),
    Detect(r::RtosDetection),
    Tasks(r::RtosTasks),
    Task(r::RtosTaskContext),
    Context(r::ContextOpened),
    Closed(r::ContextClosed),
    Breakpoint(r::Breakpoint),
    FaultConfiguration(r::FaultConfiguration),
    Resource,
    Resources(bkpt_client::protocol::resources::Resources),
    Write,
    Activity(r::ActivityStatus),
    Activities(r::ActivityList),
    ActivityRead(r::ActivityStatus),
    Trace(bkpt_client::protocol::etm::Status),
    TraceSnapshot(bkpt_client::protocol::etm::SnapshotResult),
    Marker(bkpt_client::protocol::recording::Marked),
}

pub(crate) struct Decoded {
    pub reply: Reply<Reduced>,
    pub data: Value,
    pub source: Option<m::SourceLocation>,
    pub inspection: Option<r::InspectionFrame>,
}

pub(crate) fn error(
    message: impl Into<String>,
    outcome: bkpt_client::Outcome,
) -> bkpt_client::Error {
    bkpt_client::Error {
        code: "agent_contract".into(),
        message: message.into(),
        outcome,
        remote: None,
    }
}

// Error envelopes can contain large backend details too. Bound them off the
// worker before reconciliation or observation formatting clones any subtree.
pub(crate) fn bounded_error(mut error: bkpt_client::Error) -> bkpt_client::Error {
    error.message = error.message.chars().take(2048).collect();
    if let Some(remote) = &mut error.remote {
        remote.message = remote.message.chars().take(2048).collect();
        if remote.details.as_ref().is_some_and(|details| {
            serde_json::to_vec(details).map_or(true, |bytes| bytes.len() > 12 * 1024)
        }) {
            remote.details = Some(
                json!({"truncated":true,"instruction":"Narrow the query; error details exceeded the shared observation limit"}),
            );
        }
    }
    error
}

pub(crate) fn map_reply<T, U>(reply: Reply<T>, result: U) -> Reply<U> {
    Reply {
        order: reply.order,
        event_sequence: reply.event_sequence,
        wire_bytes: reply.wire_bytes,
        session_id: reply.session_id,
        scope: reply.scope,
        state_revision: reply.state_revision,
        stop_id: reply.stop_id,
        result,
    }
}

// Runs on the blocking pool. Large results move into their reducers; only the
// bounded observation is copied for the agent and the engineer's activity view.
pub(crate) fn decode(
    reply: Reply<Value>,
    family: Family,
    frame: u32,
) -> bkpt_client::Result<Decoded> {
    let inspection = reply
        .result
        .get("inspection")
        .filter(|value| !value.is_null())
        .map(|value| {
            serde_json::from_value(value.clone()).map_err(|error| {
                self::error(
                    format!("Invalid inspection identity: {error}"),
                    bkpt_client::Outcome::Unknown,
                )
            })
        })
        .transpose()?;
    let data = if reply.wire_bytes <= 12 * 1024 {
        reply.result.clone()
    } else {
        json!({"truncated":true,"wire_bytes":reply.wire_bytes,
            "instruction":"Narrow or page the query; this reply exceeded the 12 KiB shared observation limit"})
    };
    let source_frame = reply
        .result
        .get("frames")
        .and_then(Value::as_array)
        .and_then(|frames| {
            frames.iter().find(|entry| {
                entry["level"]
                    .as_str()
                    .and_then(|level| level.parse::<u32>().ok())
                    == Some(frame)
            })
        })
        .or_else(|| reply.result.get("frame"));
    let source = source_frame.and_then(|frame| {
        let path = frame
            .get("fullname")
            .or_else(|| frame.get("file"))?
            .as_str()?;
        let line = frame.get("line")?.as_str()?.parse().ok()?;
        (path.len() <= 4096).then(|| m::SourceLocation {
            path: path.into(),
            line,
        })
    });
    let Reply {
        order,
        event_sequence,
        wire_bytes,
        session_id,
        scope,
        state_revision,
        stop_id,
        result,
    } = reply;
    macro_rules! parsed {
        ($variant:ident) => {
            Reduced::$variant(serde_json::from_value(result).map_err(|error| {
                self::error(
                    format!("Incompatible result: {error}"),
                    bkpt_client::Outcome::Unknown,
                )
            })?)
        };
    }
    let result = match family {
        Family::Run => parsed!(Run),
        Family::Group => parsed!(Group),
        Family::Frame => parsed!(Frame),
        Family::RtosDetect => parsed!(Detect),
        Family::RtosTasks => parsed!(Tasks),
        Family::RtosOpen => parsed!(Task),
        Family::ContextOpen => parsed!(Context),
        Family::ContextClose => parsed!(Closed),
        Family::Breakpoint => parsed!(Breakpoint),
        Family::Activity => parsed!(Activity),
        Family::Activities => parsed!(Activities),
        Family::ActivityRead => {
            let read: r::ActivityRead = serde_json::from_value(result).map_err(|error| {
                self::error(format!("Incompatible result: {error}"), bkpt_client::Outcome::Unknown)
            })?;
            // Samples already reach the shared journal through its ordered stream.
            // Drop the potentially large history page on this blocking thread.
            Reduced::ActivityRead(read.activity)
        }
        Family::Resources => parsed!(Resources),
        Family::FaultConfiguration => parsed!(FaultConfiguration),
        Family::Resource => Reduced::Resource,
        Family::Write => Reduced::Write,
        Family::Trace => parsed!(Trace),
        Family::TraceSnapshot => parsed!(TraceSnapshot),
        Family::Marker => parsed!(Marker),
        Family::Read => Reduced::Read,
    };
    Ok(Decoded {
        reply: Reply {
            order,
            event_sequence,
            wire_bytes,
            session_id,
            scope,
            state_revision,
            stop_id,
            result,
        },
        data,
        source,
        inspection,
    })
}

pub(crate) fn encode(mut observation: AgentObservation) -> Result<AgentObservation, String> {
    // The bounded payload plus arguments can exceed the envelope budget. Drop
    // optional input echoes first, keeping the result the engineer is witnessing.
    if serde_json::to_vec(&observation.arguments)
        .map_err(|error| error.to_string())?
        .len()
        > 1024
    {
        observation.arguments =
            json!({"omitted":true,"reason":"shared observation envelope budget"});
    }
    let mut encoded = serde_json::to_string(&observation).map_err(|error| error.to_string())?;
    if encoded.len() > 16 * 1024 {
        observation.data = json!({"truncated":true,"instruction":"Narrow the query; shared observation envelope exceeded 16 KiB"});
        observation.source = None;
        encoded = serde_json::to_string(&observation).map_err(|error| error.to_string())?;
    }
    observation.encoded = encoded.into();
    Ok(observation)
}
