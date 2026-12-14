// SPDX-License-Identifier: GPL-3.0-or-later
use crate::{Error, Result};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};

pub(crate) struct Reader<R> {
    inner: BufReader<R>,
    bytes: Vec<u8>,
    pub limit: usize,
    pub frame_bytes: usize,
}
impl<R: AsyncRead + Unpin> Reader<R> {
    pub fn new(reader: R) -> Self {
        Self {
            inner: BufReader::new(reader),
            bytes: vec![],
            limit: bkpt_protocol::MAX_MESSAGE_BYTES,
            frame_bytes: 0,
        }
    }
    /// Partial bytes live on self, so select cancellation never loses a prefix.
    pub async fn next(&mut self) -> Result<Value> {
        loop {
            let buffer = self.inner.fill_buf().await.map_err(Error::io)?;
            if buffer.is_empty() {
                return Err(Error::protocol(if self.bytes.is_empty() {
                    "Toolkit stdout closed"
                } else {
                    "Truncated JSONL frame"
                }));
            }
            let end = buffer
                .iter()
                .position(|b| *b == b'\n')
                .map(|n| n + 1)
                .unwrap_or(buffer.len());
            let complete = buffer[end - 1] == b'\n';
            // The engine bounds JSON payload bytes before appending its newline.
            if self.bytes.len() + end - usize::from(complete) > self.limit {
                return Err(Error::protocol(
                    "Toolkit frame exceeded negotiated byte limit",
                ));
            }
            self.bytes.extend_from_slice(&buffer[..end]);
            self.inner.consume(end);
            if complete {
                self.frame_bytes = self.bytes.len() - 1;
                let parsed = serde_json::from_slice(&self.bytes)
                    .map_err(|e| Error::protocol(format!("Invalid JSONL: {e}")));
                self.bytes.clear();
                return parsed;
            }
        }
    }
}
