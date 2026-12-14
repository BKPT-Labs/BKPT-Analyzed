// SPDX-License-Identifier: GPL-3.0-or-later
//! RTOS awareness: what Toolkit read about a core's kernel at one halt. The
//! kernel knowledge lives in the engine (`rtos.detect`, `rtos.tasks`,
//! `rtos.task.open`); this is the fenced, cloneable presentation of its replies.
use bkpt_client::protocol::results as r;
use bkpt_debug_model::{config::CoreRole, Connection, RunState};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// Shared replies serialize through their contents (serde's `rc` feature is off).
fn shared<T: Serialize, S: serde::Serializer>(value: &Arc<T>, serializer: S) -> Result<S::Ok, S::Error> {
    T::serialize(value, serializer)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RtosCommand {
    /// Which kernel the images contain; any core state.
    Detect { role: CoreRole },
    /// The task inventory at this halt.
    Tasks { role: CoreRole, stack_usage: bool },
    /// Open a task's saved registers as a read-only context. `halt` is the one
    /// the asker's inventory listed the task at: the open is refused at any
    /// other, since an address can name another task by then. The ticket comes
    /// back in `RtosState::open_outcome` so the asker can tell its answer apart.
    OpenTask { role: CoreRole, task: String, ticket: u64, halt: RtosHalt },
    /// Forget the saved task and end its context.
    LiveCore { role: CoreRole },
}

/// The halt a reply described. Nothing read at one halt is shown at another.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RtosHalt {
    pub session_id: String,
    pub incarnation: u64,
    pub stop_id: u64,
    pub source_revision: u64,
}
impl RtosHalt {
    pub fn current(&self, connection: Option<&Connection>, role: &CoreRole) -> bool {
        connection.is_some_and(|c| {
            c.synchronized()
                && c.session_id() == self.session_id
                && c.incarnation() == self.incarnation
                && c.cores().get(role).is_some_and(|core| {
                    core.state == RunState::Halted
                        && core.stop_id == self.stop_id
                        && core.source_revision == self.source_revision
                })
        })
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct RtosDetected {
    pub session_id: String,
    pub source_revision: u64,
    #[serde(serialize_with = "shared")]
    pub result: Arc<r::RtosDetection>,
}

#[derive(Clone, Debug, Serialize)]
pub struct RtosInventory {
    pub halt: RtosHalt,
    pub role: CoreRole,
    pub identities: std::collections::BTreeMap<bkpt_debug_model::config::ImageId, String>,
    pub stack_usage: bool,
    /// Distinct for every inventory of a session, so a view can cache per inventory.
    pub generation: u64,
    #[serde(serialize_with = "shared")]
    pub result: Arc<r::RtosTasks>,
}
impl RtosInventory {
    fn activity_context(&self, connection: Option<&Connection>, role: &CoreRole) -> Option<crate::SymbolContext> {
        if role != &self.role { return None; }
        let connection = connection.filter(|c| c.synchronized()
            && c.session_id() == self.halt.session_id && c.incarnation() == self.halt.incarnation)?;
        let core = connection.cores().get(role)?;
        if core.source_revision != self.halt.source_revision || core.artifacts != self.identities { return None; }
        Some(crate::SymbolContext { role: role.clone(), session: Some(self.halt.session_id.clone()),
            source_revision: Some(self.halt.source_revision), identities: core.artifacts.clone() })
    }
    pub fn activity_binding(&self, connection: Option<&Connection>, role: &CoreRole) -> Option<RtosActivityBinding> {
        Some(RtosActivityBinding {
            context: self.activity_context(connection, role)?,
            incarnation: self.halt.incarnation,
            address: watch_address(&self.result.pointer_address)?,
            slot: None,
        })
    }
    pub fn activity_bindings(&self, connection: Option<&Connection>, role: &CoreRole) -> Vec<RtosActivityBinding> {
        if let Some(pointer) = self.activity_binding(connection, role) { return vec![pointer]; }
        let Some(context) = self.activity_context(connection, role) else { return vec![] };
        self.result.tasks.iter().filter_map(|task| {
            let descriptor = task.slot_watch.as_ref()?;
            let image = bkpt_debug_model::config::ImageId(descriptor.image_id.clone());
            if !context.identities.contains_key(&image) { return None; }
            Some(RtosActivityBinding {
                context: context.clone(), incarnation: self.halt.incarnation,
                address: watch_address(&descriptor.address)?,
                slot: Some(SlotActivity::new(task)?),
            })
        }).collect()
    }
    pub fn task(&self, address: &str) -> Option<&r::RtosTask> {
        self.result.tasks.iter().find(|t| t.address == address)
    }
    /// The task a current-task pointer value names, as the halt listed it.
    pub fn name_of(&self, pointer: u64) -> Option<&str> {
        if pointer == 0 {
            return self.result.idle_name.as_deref();
        }
        self.result
            .tasks
            .iter()
            .find(|t| parse_address(&t.address) == Some(pointer))
            .map(|t| t.name.as_str())
    }
    /// Values of the current-task pointer and their names, for an enum lane.
    pub fn pointer_names(&self) -> Vec<(u64, String)> {
        let mut names: Vec<(u64, String)> = self
            .result
            .tasks
            .iter()
            .filter_map(|t| parse_address(&t.address).map(|a| (a, t.name.clone())))
            .collect();
        if let Some(idle) = &self.result.idle_name {
            names.push((0, idle.clone()));
        }
        names
    }
}

/// The wire label is capped at 128 bytes; keep the task and slot suffix on long Rust paths.
pub(crate) fn range_label(name: &str) -> &str {
    let mut start = name.len().saturating_sub(128);
    while !name.is_char_boundary(start) { start += 1; }
    &name[start..]
}

pub(crate) fn watch_address(text: &str) -> Option<u64> {
    parse_address(text).filter(|a| *a != 0 && *a <= u64::from(u32::MAX) && a % 4 == 0)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlotActivity {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_address: Option<u64>,
    pub image_id: String,
    pub name: String,
    pub spawned_mask: u32,
    pub queued_mask: u32,
}
impl SlotActivity {
    pub fn new(task: &r::RtosTask) -> Option<Self> {
        let desc = task.slot_watch.as_ref()?;
        let byte_flags = [1, 1 << 8, 1 << 16, 1 << 24];
        if !byte_flags.contains(&desc.spawned_mask) || !byte_flags.contains(&desc.queued_mask)
            || desc.spawned_mask == desc.queued_mask { return None; }
        Some(Self { task_address: parse_address(&task.address), image_id: desc.image_id.clone(), name: task.name.clone(),
            spawned_mask: desc.spawned_mask, queued_mask: desc.queued_mask })
    }
    pub fn states(&self) -> [(u32, &'static str); 4] {
        [(0, "Free"), (self.spawned_mask, "Spawned"), (self.queued_mask, "Free (queued)"),
         (self.spawned_mask | self.queued_mask, "Queued")]
    }
    pub fn label(&self, word: u32) -> &'static str {
        self.states().into_iter().find(|(value, _)| *value == word).map_or("Unknown", |(_, label)| label)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RtosActivityBinding {
    pub context: crate::SymbolContext,
    pub incarnation: u64,
    pub address: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slot: Option<SlotActivity>,
}
impl RtosActivityBinding {
    pub fn current(&self, connection: Option<&Connection>, role: &CoreRole) -> bool {
        &self.context.role == role && self.context.current(connection)
            && connection.is_some_and(|c| c.synchronized() && c.incarnation() == self.incarnation)
    }
    pub(crate) fn range(&self, interval_ms: u64) -> bkpt_client::protocol::operations::WatchRange {
        bkpt_client::protocol::operations::WatchRange {
            r#type: Some(bkpt_client::protocol::inspection::ScalarType::U32),
            label: Some(self.slot.as_ref().map_or("RTOS activity", |s| range_label(&s.name)).into()),
            address: format!("0x{:x}", self.address), length: 4,
            interval_ms: Some(interval_ms), halted_only: false,
        }
    }
    pub(crate) fn scalar(&self, value: &r::SampleValue) -> Option<bkpt_client::protocol::inspection::Scalar> {
        // Toolkit's current RTOS contract supplies 32-bit little-endian pointers.
        // Keep that wire-format restriction here, outside the view/model.
        if value.length != 4 || value.contents.len() != 8 { return None; }
        let mut bytes = [0; 4];
        for (index, byte) in bytes.iter_mut().enumerate() {
            *byte = u8::from_str_radix(value.contents.get(index * 2..index * 2 + 2)?, 16).ok()?;
        }
        Some(bkpt_client::protocol::inspection::Scalar {
            value: f64::from(u32::from_le_bytes(bytes)), r#type: crate::ScalarType::U32, exact: None,
        })
    }
}

pub fn parse_address(text: &str) -> Option<u64> {
    let hex = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X"))?;
    u64::from_str_radix(hex, 16).ok()
}

#[derive(Clone, Debug, Serialize)]
pub struct SavedTask {
    pub halt: RtosHalt,
    pub context_id: String,
    pub task: r::RtosTask,
    #[serde(serialize_with = "shared")]
    pub registers: Arc<r::RtosRegisters>,
    pub frames: usize,
}

/// How the last `OpenTask` ended: the context it opened, or none when it failed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RtosOpenOutcome {
    pub ticket: u64,
    pub context_id: Option<String>,
}

/// One core's RTOS presentation. `revision` changes with every field change so
/// a view can tell a new reply from a coalesced snapshot cheaply.
#[derive(Clone, Debug, Default, Serialize)]
pub struct RtosState {
    pub detection: Option<RtosDetected>,
    pub inventory: Option<RtosInventory>,
    pub saved: Option<SavedTask>,
    pub busy: Option<String>,
    pub error: Option<String>,
    /// The error is a refusal that another action's settling clears: ask again.
    pub retryable: bool,
    pub revision: u64,
    pub open_outcome: Option<RtosOpenOutcome>,
    /// An inventory asked for while one was being read; it runs next.
    #[serde(skip)]
    pub queued_tasks: Option<bool>,
}
impl RtosState {
    pub fn inventory_at(&self, connection: Option<&Connection>, role: &CoreRole) -> Option<&RtosInventory> {
        self.inventory.as_ref().filter(|i| i.halt.current(connection, role))
    }
    pub fn saved_at(&self, connection: Option<&Connection>, role: &CoreRole) -> Option<&SavedTask> {
        self.saved.as_ref().filter(|s| s.halt.current(connection, role))
    }
    pub fn detection_for(&self, connection: Option<&Connection>, role: &CoreRole) -> Option<&RtosDetected> {
        self.detection.as_ref().filter(|d| {
            connection.is_some_and(|c| {
                c.session_id() == d.session_id
                    && c.cores().get(role).is_some_and(|core| core.source_revision == d.source_revision)
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pointer_names_follow_the_inventory() {
        let inventory = RtosInventory {
            halt: RtosHalt { session_id: "s".into(), incarnation: 1, stop_id: 1, source_revision: 1 },
            role: "control".into(),
            identities: Default::default(),
            stack_usage: false,
            generation: 1,
            result: Arc::new(r::RtosTasks {
                kernel: "threadx".into(), version: None, layout: String::new(), scheduler_running: true, scheduler_suspended: false,
                current: Some("0x20001000".into()),
                tasks: vec![r::RtosTask { slot_watch: None,
                    address: "0x20001000".into(), name: "sensor".into(), state: "running".into(), detail: None, priority: Some(1), base_priority: None,
                    number: None, current: true, stack: None, mutexes_held: None, runtime: None, run_count: None, entry: None, wait: None,
                    notifications: vec![], warnings: vec![],
                }],
                truncated: false, stack_fill: false, stack_fill_reason: String::new(), notes: vec![], pointer_address: "0x20000010".into(),
                roster_address: None, roster_version: None, roster_changes_on_write: true, switch_expression: "_tx_thread_execute_ptr".into(),
                idle_name: Some("Idle / scheduler".into()), reads: 1, bytes: 4, elapsed_ms: 1,
            }),
        };
        assert_eq!(inventory.name_of(0x2000_1000), Some("sensor"));
        assert_eq!(inventory.name_of(0), Some("Idle / scheduler"));
        assert_eq!(inventory.name_of(7), None);
        assert_eq!(inventory.pointer_names().len(), 2);
    }
}
