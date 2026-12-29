// SPDX-License-Identifier: GPL-3.0-or-later
use crate::{
    driver::{drive, encode, success, Command, Delivery},
    framing::Reader,
    operations::Operation,
    *,
};
use bkpt_protocol::{results as r, Request, MAX_MESSAGE_BYTES, PROTOCOL_MAJOR, PROTOCOL_MINOR};
use serde_json::json;
use std::{collections::BTreeMap, sync::Arc};
use tokio::{
    io::{AsyncRead, AsyncWrite, AsyncWriteExt},
    sync::{mpsc, oneshot, watch},
    task::JoinHandle,
    time::timeout,
};

#[derive(Clone)]
pub struct Client {
    commands: mpsc::Sender<Command>,
    capabilities: Arc<Capabilities>,
    pub state: watch::Receiver<ConnectionState>,
}
impl Client {
    pub fn capabilities(&self) -> &Capabilities {
        &self.capabilities
    }

    /// Dropping this future abandons delivery only. An admitted operation may
    /// already have executed; its wire slot stays occupied until its reply drains.
    pub async fn call<O: Operation>(
        &self,
        args: O::Arguments,
        options: CallOptions,
    ) -> Result<Reply<O::Output>> {
        let description = self
            .capabilities
            .operation(O::NAME)
            .ok_or_else(|| Error::new("unsupported", O::NAME, Outcome::NotSent))?;
        let args = serde_json::to_value(args)
            .map_err(|e| Error::new("arguments", e.to_string(), Outcome::NotSent))?;
        let parsed = bkpt_protocol::Operation::parse(O::NAME, &args)
            .map_err(|e| Error::new("arguments", e.to_string(), Outcome::NotSent))?;
        if description.scope != parsed.scope() {
            return Err(Error::new(
                "capabilities",
                "Operation scope changed",
                Outcome::NotSent,
            ));
        }
        let reply = self.call_dynamic(O::NAME, args, options).await?;
        let result = serde_json::from_value(reply.result)
            .map_err(|e| Error::protocol(format!("{} reply: {e}", O::NAME)))?;
        Ok(Reply {
            order: reply.order,
            event_sequence: reply.event_sequence,
            wire_bytes: reply.wire_bytes,
            session_id: reply.session_id,
            scope: reply.scope,
            state_revision: reply.state_revision,
            stop_id: reply.stop_id,
            result,
        })
    }

    /// The host applies actor policy; the engine validates the negotiated
    /// operation's arguments. New operation names need no local protocol enum.
    pub async fn call_dynamic(
        &self,
        name: &str,
        args: serde_json::Value,
        options: CallOptions,
    ) -> Result<Reply<serde_json::Value>> {
        if !matches!(*self.state.borrow(), ConnectionState::Connected) {
            return Err(Error::new("closed", "Toolkit connection is not usable", Outcome::NotSent));
        }
        let description = self.capabilities.operation(name)
            .ok_or_else(|| Error::new("unsupported", name, Outcome::NotSent))?;
        if !args.is_object() {
            return Err(Error::new("arguments", "Operation arguments must be an object", Outcome::NotSent));
        }
        if description.scope == "core" && options.scope.is_none() {
            return Err(Error::new(
                "scope",
                "Core operations require explicit scope",
                Outcome::NotSent,
            ));
        }
        if !matches!(description.scope.as_str(), "engine" | "target" | "core")
            || (description.scope == "engine" && options.scope.is_some())
        {
            return Err(Error::new("scope", "Operation scope is incompatible", Outcome::NotSent));
        }
        // Optional frame/image arguments must not silently acquire legacy semantics.
        for key in ["frame", "image_id"] {
            if args.get(key).is_some_and(|v| !v.is_null())
                && !self.capabilities.supports_argument(name, key)
            {
                return Err(Error::new(
                    "unsupported",
                    format!("{name} does not advertise {key}"),
                    Outcome::NotSent,
                ));
            }
        }
        let request = Request {
            id: "pending".into(),
            op: name.into(),
            args,
            scope: options.scope,
            expected_state_revision: options.expected_state_revision,
            timeout_ms: options.timeout_ms,
        };
        request
            .deadline_ms()
            .map_err(|e| Error::new("arguments", e.to_string(), Outcome::NotSent))?;
        let (tx, rx) = oneshot::channel();
        self.commands
            .try_send(Command { request, reply: tx })
            .map_err(|e| Error::new("busy", e.to_string(), Outcome::NotSent))?;
        rx
            .await
            .map_err(|_| Error::new("closed", "Client driver stopped", Outcome::Unknown))?
    }
}

/// Owns transport lifetime. Keep the state receiver alongside the event stream:
/// a critical queue overflow is a connection failure, never an unnoticed gap.
pub struct Connection {
    pub client: Client,
    pub hello: r::Hello,
    pub events: EventStream,
    pub samples: SampleStream,
    stop: Option<oneshot::Sender<()>>,
    driver: Option<JoinHandle<()>>,
}
impl Connection {
    /// Closes transport (EOF), not a confirmed target cleanup. ProcessClient's
    /// shutdown reports engine.exit and the child exit separately.
    pub async fn close(mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(driver) = self.driver.take() {
            let _ = driver.await;
        }
    }
}
impl Drop for Connection {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
    }
}

pub async fn connect<R, W>(read: R, mut write: W, options: Options) -> Result<Connection>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    options.validate()?;
    let mut read = Reader::new(read);
    let (hello, capabilities) = timeout(options.handshake_timeout, async {
        let hello: r::Hello = serde_json::from_value(read.next().await?)
            .map_err(|e| Error::protocol(e.to_string()))?;
        if hello.protocol.major != PROTOCOL_MAJOR
            || !(256..=MAX_MESSAGE_BYTES).contains(&hello.max_message_bytes)
        {
            return Err(Error::protocol(
                "Unsupported Toolkit protocol or message limit",
            ));
        }
        read.limit = hello.max_message_bytes;
        let request = Request {
            id: "1".into(),
            op: "initialize".into(),
            args: json!({"protocol":{"major":PROTOCOL_MAJOR,"minor":PROTOCOL_MINOR}}),
            scope: None,
            expected_state_revision: None,
            timeout_ms: Some(options.handshake_timeout.as_millis() as u64),
        };
        let bytes = encode(&request, read.limit)?;
        write.write_all(&bytes).await.map_err(Error::io)?;
        write.flush().await.map_err(Error::io)?;
        let value = read.next().await?;
        let response = success(value)?;
        if response.id != "1" {
            return Err(Error::protocol("Initialize response ID mismatch"));
        }
        let initialized: r::Initialized =
            serde_json::from_value(response.result).map_err(|e| Error::protocol(e.to_string()))?;
        if !initialized.initialized || initialized.capabilities.len() > 1024 {
            return Err(Error::protocol("Invalid initialization capabilities"));
        }
        let mut capabilities = BTreeMap::new();
        for description in initialized.capabilities {
            if capabilities
                .insert(description.name.clone(), description)
                .is_some()
            {
                return Err(Error::protocol("Duplicate operation capability"));
            }
        }
        if !capabilities.contains_key("initialize") {
            return Err(Error::protocol("Missing initialize capability"));
        }
        Ok((hello, Capabilities { operations: capabilities, probes: initialized.probes }))
    })
    .await
    .map_err(|_| {
        Error::new(
            "handshake_timeout",
            "Toolkit did not initialize in time",
            Outcome::NotSent,
        )
    })??;
    let (commands, receiver) = mpsc::channel(options.max_in_flight);
    let (events, event_rx) = mpsc::channel(options.event_capacity);
    let (samples, sample_rx) = mpsc::channel(options.sample_capacity);
    let (lost, loss_rx) = watch::channel(0);
    let (state, state_rx) = watch::channel(ConnectionState::Connected);
    let (stop, stop_rx) = oneshot::channel();
    let client = Client {
        commands,
        capabilities: Arc::new(capabilities),
        state: state_rx,
    };
    let driver = tokio::spawn(drive(
        read,
        write,
        options,
        receiver,
        Delivery {
            events,
            samples,
            lost,
            state,
        },
        stop_rx,
    ));
    Ok(Connection {
        client,
        hello,
        events: EventStream(event_rx),
        samples: SampleStream {
            receiver: sample_rx,
            lost: loss_rx,
        },
        stop: Some(stop),
        driver: Some(driver),
    })
}
