// SPDX-License-Identifier: GPL-3.0-or-later
//! Deterministic test seam. Never connected by either production application.
//! Cancelled requests deliberately remain deliverable to exercise late replies.
use crate::*;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default)]
pub struct SimulatedTransport {
    requests: BTreeMap<RequestId, InspectionRequest>,
    cancelled: BTreeSet<RequestId>,
}

impl SimulatedTransport {
    pub fn execute(&mut self, effects: Vec<Effect>) -> Result<(), String> {
        for effect in effects {
            match effect {
                Effect::Inspect(request) => {
                    if self.requests.len() >= 256 {
                        return Err("Simulated transport queue is full".into());
                    }
                    self.requests.insert(request.id, *request);
                }
                Effect::CancelRead(id) => {
                    if self.requests.contains_key(&id) {
                        self.cancelled.insert(id);
                    }
                }
            }
        }
        Ok(())
    }

    pub fn requests(&self) -> &BTreeMap<RequestId, InspectionRequest> {
        &self.requests
    }
    pub fn was_cancelled(&self, id: RequestId) -> bool {
        self.cancelled.contains(&id)
    }

    pub fn reply(&mut self, id: RequestId, variables: Vec<Variable>) -> InspectionReply {
        let request = self.requests.remove(&id).expect("reply to a sent request");
        self.cancelled.remove(&id);
        InspectionReply {
            request: id,
            context: request.context,
            result: Ok(InspectionData::Variables(variables)),
        }
    }
}
