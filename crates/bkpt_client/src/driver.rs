// SPDX-License-Identifier: GPL-3.0-or-later
use crate::{events::*, framing::Reader, *};
use bkpt_protocol::{results as r, Request};
use serde_json::Value;
use std::{collections::BTreeMap, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncWrite, AsyncWriteExt},
    sync::{mpsc, oneshot, watch},
    time::{timeout, Instant},
};

pub(crate) struct Command {
    pub request: Request,
    pub reply: oneshot::Sender<Result<Reply<Value>>>,
}
struct Pending {
    scope: Option<bkpt_protocol::Scope>,
    deadline: Instant,
    reply: Option<oneshot::Sender<Result<Reply<Value>>>>,
}

pub(crate) fn encode(request: &Request, limit: usize) -> Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec(request).map_err(|e| Error::protocol(e.to_string()))?;
    bytes.push(b'\n');
    if bytes.len() > limit {
        return Err(Error::new(
            "message_too_large",
            "Request exceeds the negotiated byte limit",
            Outcome::NotSent,
        ));
    }
    Ok(bytes)
}

pub(crate) fn success(value: Value) -> Result<r::Success> {
    match value["ok"].as_bool() {
        Some(true) => serde_json::from_value(value).map_err(|e| Error::protocol(e.to_string())),
        Some(false) => {
            let failure: r::Failure =
                serde_json::from_value(value).map_err(|e| Error::protocol(e.to_string()))?;
            Err(Error {
                code: failure.error.code.clone(),
                message: failure.error.message.clone(),
                outcome: Outcome::Rejected,
                remote: Some(Box::new(failure.error)),
            })
        }
        None => Err(Error::protocol("Response needs a boolean ok field")),
    }
}

pub(crate) struct Delivery {
    pub events: mpsc::Sender<Event>,
    pub samples: mpsc::Sender<Event>,
    pub lost: watch::Sender<u64>,
    pub state: watch::Sender<ConnectionState>,
}

pub(crate) async fn drive<R, W>(
    mut reader: Reader<R>,
    mut writer: W,
    options: Options,
    mut commands: mpsc::Receiver<Command>,
    delivery: Delivery,
    mut stop: oneshot::Receiver<()>,
) where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let (writes, mut write_rx) = mpsc::channel::<Vec<u8>>(options.max_in_flight);
    let (write_failed, mut failure) = oneshot::channel();
    let writer_task = tokio::spawn(async move {
        while let Some(bytes) = write_rx.recv().await {
            let sent = timeout(Duration::from_secs(3), async {
                writer.write_all(&bytes).await?;
                writer.flush().await
            })
            .await;
            if !matches!(sent, Ok(Ok(()))) {
                let _ = write_failed.send(Error::new(
                    "write_failed",
                    "Toolkit input closed or stopped draining",
                    Outcome::Unknown,
                ));
                return;
            }
        }
    });
    let mut pending: BTreeMap<String, Pending> = BTreeMap::new();
    let mut id = 1u64;
    let mut order = 2u64;
    let mut event_sequence = 0u64;
    let terminal = loop {
        let deadline = pending
            .values()
            .filter(|p| p.reply.is_some())
            .map(|p| p.deadline)
            .min();
        tokio::select! {
            _ = &mut stop => break None,
            error = &mut failure => break Some(error.unwrap_or_else(|_| Error::protocol("Writer stopped"))),
            value = reader.next() => {
                order += 1;
                match value.and_then(|v| receive(v, reader.frame_bytes, order, &mut event_sequence, &mut pending, &delivery)) {
                    Ok(()) => {}, Err(error) => break Some(error),
                }
            }
            _ = tokio::time::sleep_until(deadline.unwrap_or_else(|| Instant::now() + Duration::from_secs(3600))), if deadline.is_some() => {
                for p in pending.values_mut().filter(|p| p.deadline <= Instant::now()) {
                    if let Some(reply) = p.reply.take() {
                        let _ = reply.send(Err(Error::new("deadline", "No Toolkit reply; operation outcome is unknown and will not be retried", Outcome::Unknown)));
                    }
                }
            }
            command = commands.recv() => {
                let Some(mut command) = command else { break None; };
                if command.reply.is_closed() { continue; }
                if pending.len() >= options.max_in_flight {
                    let _ = command.reply.send(Err(Error::new("busy", "Too many outstanding replies; wait for them to drain", Outcome::NotSent)));
                    continue;
                }
                if id == u64::MAX {
                    let _ = command.reply.send(Err(Error::new("request_limit", "Request ID space exhausted; open a new connection", Outcome::NotSent)));
                    continue;
                }
                id += 1;
                command.request.id = id.to_string();
                let bytes = match encode(&command.request, reader.limit) {
                    Ok(bytes) => bytes, Err(error) => { let _ = command.reply.send(Err(error)); continue; }
                };
                let deadline = Instant::now() + Duration::from_millis(command.request.deadline_ms().expect("validated request")) + options.reply_grace;
                pending.insert(command.request.id.clone(), Pending { scope: command.request.scope, deadline, reply: Some(command.reply) });
                if writes.try_send(bytes).is_err() { break Some(Error::protocol("Toolkit writer queue unavailable")); }
            }
        }
    };
    commands.close();
    let pending_error = terminal.clone().unwrap_or_else(|| {
        Error::new(
            "closed",
            "Transport closed; target cleanup is not confirmed",
            Outcome::Unknown,
        )
    });
    delivery.state.send_replace(match terminal {
        Some(e) => ConnectionState::Failed(e),
        None => ConnectionState::Closed,
    });
    for (_, p) in pending {
        if let Some(reply) = p.reply {
            let _ = reply.send(Err(pending_error.clone()));
        }
    }
    while let Ok(command) = commands.try_recv() {
        let _ = command.reply.send(Err(Error::new(
            "closed",
            "Transport closed before request admission",
            Outcome::NotSent,
        )));
    }
    writer_task.abort();
    let _ = writer_task.await;
}

fn receive(
    value: Value,
    wire_bytes: usize,
    order: u64,
    event_sequence: &mut u64,
    pending: &mut BTreeMap<String, Pending>,
    delivery: &Delivery,
) -> Result<()> {
    if value["type"] == "event" {
        let event = Event::decode(order, value)?;
        if event.sequence
            != event_sequence
                .checked_add(1)
                .ok_or_else(|| Error::protocol("Event sequence exhausted"))?
        {
            return Err(Error::protocol(
                "Event sequence gap or regression; state needs resynchronization",
            ));
        }
        *event_sequence = event.sequence;
        if event.bulk() {
            if delivery.samples.try_send(event).is_err() {
                delivery.lost.send_modify(|n| *n = n.saturating_add(1));
            }
        } else if delivery.events.try_send(event).is_err() {
            return Err(Error::protocol(
                "Reliable event queue unavailable; state needs resynchronization",
            ));
        }
        return Ok(());
    }
    let id = value["id"]
        .as_str()
        .ok_or_else(|| Error::protocol("Response has no request identity"))?;
    let p = pending
        .remove(id)
        .ok_or_else(|| Error::protocol("Unexpected or duplicate response ID"))?;
    let response = success(value);
    if let Ok(response) = &response {
        if let Some(expected) = &p.scope {
            if !response.scope.as_ref().is_some_and(|s| {
                s.core_id == expected.core_id && s.context_id == expected.context_id
            }) || response.session_id.is_none()
                || response.state_revision.is_none()
                || response.stop_id.is_none()
            {
                let error =
                    Error::protocol("Scoped reply is missing or mismatches its actual context");
                if let Some(reply) = p.reply {
                    let _ = reply.send(Err(error.clone()));
                }
                return Err(error);
            }
        }
    }
    if let Some(reply) = p.reply {
        let _ = reply.send(response.map(|r| Reply {
            order,
            event_sequence: *event_sequence,
            wire_bytes,
            session_id: r.session_id,
            scope: r.scope,
            state_revision: r.state_revision,
            stop_id: r.stop_id,
            result: r.result,
        }));
    }
    Ok(())
}
