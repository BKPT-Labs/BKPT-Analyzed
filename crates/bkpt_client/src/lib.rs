// SPDX-License-Identifier: GPL-3.0-or-later
//! Single-owner typed JSONL client. This library never owns a probe or retries a
//! command. Hosts execute it on a Tokio runtime and keep presentation state apart.
mod connection;
mod driver;
mod events;
mod framing;
pub mod operations;
mod process;
mod types;

pub use bkpt_protocol as protocol;
pub use connection::{connect, Client, Connection};
pub use events::{Event, EventBody, EventStream, SampleStream};
pub use process::{ProcessClient, ProcessExit, ProcessOptions};
pub use types::*;
