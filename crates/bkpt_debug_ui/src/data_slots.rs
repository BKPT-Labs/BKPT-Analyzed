// SPDX-License-Identifier: GPL-3.0-or-later
//! Who has the data comparators (DWT) of a core: the trace, a watchpoint that halts, the program or nobody.
use crate::{workspace::button, DebugWorkspace, PanelKind};
use bkpt_debug_model::{config::CoreRole, RunState};
use bkpt_debug_runtime::{AppliedWatch, CaptureMode, DataComparators, HardwareBinding, SymbolWatch, WatchFunction, WatchSource};
use gpui::{prelude::*, *};
use std::collections::BTreeMap;
use va_gpui_kit::theme::{sp, Palette, MONO_FONT};

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SlotUse {
    Traced,
    Halts,
    /// The instruction trace begins, ends or triggers there.
    Placed,
    /// Set by the program or another tool.
    Foreign,
    Free,
    /// No report says whether somebody has it.
    Uncounted,
    /// Asked for, and no comparator has it yet.
    Waiting,
}
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub(crate) struct DataSlot {
    pub number: Option<u32>,
    pub usage: SlotUse,
    pub name: String,
    pub detail: String,
    /// The image and the full name of the watch. Toolkit only has a shortened name.
    pub watch: Option<(String, String)>,
}
impl DataSlot {
    fn belongs_to(&self, watch: &SymbolWatch) -> bool {
        match &self.watch {
            Some((image, name)) => image == &watch.image && name == &watch.name,
            None => self.name == trace_name(watch),
        }
    }
}

/// The name under which Studio hands a watch to Toolkit.
fn trace_name(watch: &SymbolWatch) -> String {
    format!("{}:{}", watch.image, watch.name).chars().take(47).collect()
}
fn access(source: WatchSource) -> &'static str {
    match source {
        WatchSource::DataRead => "reads",
        WatchSource::DataAccess => "reads and writes",
        _ => "writes",
    }
}

/// `known` is what Toolkit reported at the last halt, `applied` what a running capture uses now, with `bindings` in the same order.
pub(crate) fn data_slots(total: Option<u32>, known: Option<&DataComparators>, applied: Option<&[AppliedWatch]>, bindings: &[HardwareBinding], requested: &[SymbolWatch]) -> Vec<DataSlot> {
    let mut slots = BTreeMap::new();
    if let Some(known) = known {
        for number in &known.foreign {
            slots.insert(*number, DataSlot { number: Some(*number), usage: SlotUse::Foreign, name: "In use by somebody else".into(),
                detail: "set by the program or another tool".into(), watch: None });
        }
        for slot in &known.slots {
            let (usage, name) = match (slot.purpose.as_str(), slot.owner.as_str()) {
                ("halt", _) => (SlotUse::Halts, None),
                // The list of a running capture is newer than the one of the last halt.
                (_, "hardware-trace") if applied.is_some() => continue,
                (_, "hardware-trace") => (SlotUse::Traced, None),
                (_, "instruction-trace") => (SlotUse::Placed, Some("Instruction trace".to_owned())),
                (_, owner) => (SlotUse::Foreign, Some(owner.to_owned())),
            };
            slots.insert(slot.slot, DataSlot {
                number: Some(slot.slot),
                usage,
                name: slot.name.clone().or(name).unwrap_or_else(|| slot.address.clone()),
                detail: format!("{} · {} bytes at {}", slot.access, slot.size, slot.address),
                watch: None,
            });
        }
    }
    for (index, entry) in applied.into_iter().flatten().enumerate() {
        let what = match entry.watch.function {
            WatchFunction::DataR => "reads", WatchFunction::DataW => "writes", WatchFunction::DataRw => "reads and writes",
            WatchFunction::Pc => "program counter", WatchFunction::Address => "address",
        };
        slots.insert(entry.comparator.into(), DataSlot {
            number: Some(entry.comparator.into()), usage: SlotUse::Traced, name: entry.watch.name.clone(),
            detail: format!("{what} · {} bytes at {}", entry.watch.size, entry.watch.addr),
            watch: bindings.get(index).map(|binding| (binding.image.clone(), binding.name.clone())),
        });
    }
    for number in 0..total.or(known.map(|known| known.total)).unwrap_or(0) {
        let (usage, name) = if known.is_some() { (SlotUse::Free, "Free") } else { (SlotUse::Uncounted, "Not counted") };
        slots.entry(number).or_insert_with(|| DataSlot { number: Some(number), usage, name: name.into(), detail: String::new(), watch: None });
    }
    let mut rows: Vec<_> = slots.into_values().collect();
    for watch in requested.iter().filter(|watch| watch.enabled && watch.source.hardware()) {
        if !rows.iter().any(|row| row.usage == SlotUse::Traced && row.belongs_to(watch)) {
            rows.push(DataSlot { number: None, usage: SlotUse::Waiting, name: trace_name(watch), detail: access(watch.source).into(),
                watch: Some((watch.image.clone(), watch.name.clone())) });
        }
    }
    rows
}

impl DebugWorkspace {
    pub(crate) fn core_data_slots(&self, role: &CoreRole) -> Vec<DataSlot> {
        let snapshot = &self.live.snapshot;
        let connection = snapshot.connection.as_ref();
        let session = connection.map(|connection| connection.session_id());
        let current = self.current_comparators(role);
        let known = current
            .or_else(|| self.live.trace_ui.slots.get(role).filter(|(owner, _)| Some(owner.as_str()) == session).map(|(_, dwt)| dwt));
        let watch = snapshot.live_watches.get(role);
        // Without a capture the traces of an older report are over.
        let applied = watch.and_then(|watch| watch.hardware.as_ref())
            .filter(|capture| capture.state == "running").and_then(|capture| capture.trace.as_ref())
            .map(|trace| trace.applied_watches.as_slice()).or_else(|| current.is_none().then_some(&[]));
        let endpoint = connection.and_then(|connection| connection.cores().get(role)).map(|core| core.endpoint.as_str());
        let scanned = snapshot.scan.as_ref().and_then(|scan| {
            scan.hardware.cores.iter().find(|core| Some(core.core_id.as_str()) == endpoint)
        }).and_then(|core| core.dwt.comparators);
        data_slots(scanned, known, applied, watch.map_or(&[], |watch| watch.hardware_bindings.as_slice()), &self.symbol_watch_intents(role))
    }
    fn current_comparators(&self, role: &CoreRole) -> Option<&DataComparators> {
        self.live.snapshot.resources.get(role).and_then(|inventory| inventory.resources.as_ref()).map(|resources| &resources.dwt)
    }
    /// Why the list has no numbered slots.
    fn uncounted_slots(&self, role: &CoreRole, is_attached: bool) -> String {
        if !is_attached { return "Connect to see how many this core has.".into(); }
        let inventory = self.live.snapshot.resources.get(role);
        if let Some(reason) = self.current_comparators(role).and_then(|dwt| dwt.uncounted.as_ref())
            .or_else(|| inventory.and_then(|inventory| inventory.error.as_ref())) {
            return format!("Not counted: {reason}");
        }
        if self.current_comparators(role).is_some() { "This core reports none.".into() } else { "Counted when this core halts the next time.".into() }
    }
    /// The watch goes on, but without a slot.
    fn free_data_slot(&mut self, role: &CoreRole, image: &str, name: &str, cx: &mut Context<Self>) {
        let mut watches = self.symbol_watch_intents(role);
        for watch in watches.iter_mut().filter(|watch| watch.image == image && watch.name == name) { watch.source = WatchSource::Poll; }
        self.set_symbol_watches(role.clone(), watches, cx);
    }
    /// Bring the slot of a watch in front, after somebody has asked for a data trace.
    pub(crate) fn show_data_slot(&mut self, role: &CoreRole, watch: &SymbolWatch, cx: &mut Context<Self>) {
        self.live.trace_ui.acquisition.etm_tab = false;
        self.live.trace_ui.highlight = Some((role.clone(), watch.image.clone(), watch.name.clone()));
        let position = self.live.setup.as_ref().and_then(|setup| setup.session.cores.iter().position(|core| &core.role == role));
        // The first child of the view are its tabs.
        if let Some(position) = position { self.live.trace_ui.scroll.scroll_to_top_of_item(position + 1); }
        self.reveal_panel(PanelKind::HardwareTrace, cx);
    }
    pub(crate) fn data_slot_table(&self, role: &CoreRole, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let rows = self.core_data_slots(role);
        let simulated = self.live.setup.as_ref().is_some_and(|setup| setup.uses_simulator());
        // A simulator does not say what comparators it has.
        if simulated && rows.is_empty() { return div().into_any_element(); }
        let mode = self.capture_draft(role).mode;
        let numbered = rows.iter().filter(|row| row.number.is_some()).count();
        let free = rows.iter().filter(|row| row.usage == SlotUse::Free).count();
        let waiting = rows.iter().any(|row| row.usage == SlotUse::Waiting);
        let core = self.live.snapshot.connection.as_ref().and_then(|connection| connection.cores().get(role));
        let watch = self.live.snapshot.live_watches.get(role);
        let intents = self.symbol_watch_intents(role);
        let counted = rows.iter().all(|row| row.usage != SlotUse::Uncounted);
        let halted = core.is_some_and(|core| core.state == RunState::Halted);
        let title = match (numbered, counted) {
            (0, _) => "DATA SLOTS (DWT)".to_owned(),
            (_, false) => format!("DATA SLOTS (DWT) · {numbered}"),
            (_, true) if halted => format!("DATA SLOTS (DWT) · {free} of {numbered} free"),
            (_, true) => format!("DATA SLOTS (DWT) · {free} of {numbered} free at the last halt"),
        };
        let count_failed = halted && self.current_comparators(role).is_none()
            && self.live.snapshot.resources.get(role).is_some_and(|inventory| inventory.error.is_some());
        let selector = format!("data-slots-{}", role.0);
        let mut table = div().debug_selector(move || selector).flex().flex_col().gap(sp(3.)).p(sp(8.)).border_1().border_color(p.border)
            .child(div().flex().items_center().gap(sp(6.))
                .child(div().flex_1().text_color(p.text_faint).child(title))
                .child(crate::trace_capture::trace_help(format!("data-slots-help-{}", role.0),
                    "The core has a few comparators for data. Each one either sends the accesses to one variable out of the SWO pin or halts the core at them. Data traces, watchpoints and the places of the instruction trace share them. A comparator sees what the CPU reads and writes. DMA and other cores are invisible to it.")));
        for (index, row) in rows.iter().enumerate() {
            let intent = intents.iter().find(|watch| watch.source.hardware() && row.belongs_to(watch)).cloned();
            let chosen = intent.as_ref().zip(self.live.trace_ui.highlight.as_ref())
                .is_some_and(|(watch, (owner, image, name))| owner == role && image == &watch.image && name == &watch.name);
            let state = match row.usage {
                SlotUse::Traced => "Recorded over SWO",
                SlotUse::Halts => "Halts the core",
                SlotUse::Placed => "Tells the trace where to act",
                SlotUse::Foreign | SlotUse::Free | SlotUse::Uncounted => "",
                SlotUse::Waiting if core.is_none() => "Waits for a debug session",
                SlotUse::Waiting if mode != CaptureMode::OnChip => "Not recorded: SWO trace is off",
                SlotUse::Waiting if watch.is_some_and(|watch| watch.pending) => "Updating…",
                SlotUse::Waiting if core.is_some_and(|core| core.state == RunState::Running) && !self.live.snapshot.captures_while_running(role) =>
                    "Pause this core to use it",
                SlotUse::Waiting => "Not recorded",
            };
            let selector = format!("data-slot-{}-{}", row.number.map_or_else(|| "waiting".into(), |number| (number + 1).to_string()), role.0);
            table = table.child(div().debug_selector(move || selector).flex().flex_wrap().items_center().gap(sp(8.)).px(sp(4.)).py(sp(1.))
                .when(chosen, |line| line.bg(p.accent_soft))
                .child(div().w(sp(46.)).flex_shrink_0().text_color(p.text_faint).child(row.number.map_or_else(|| "None".into(), |number| format!("Slot {}", number + 1))))
                .child(div().min_w(sp(110.)).text_ellipsis().text_color(match row.usage { SlotUse::Free | SlotUse::Uncounted => p.text_faint, SlotUse::Foreign => p.text_dim, _ => p.accent })
                    .child(row.name.clone()))
                // Without text these would still take lines of their own in a narrow tile.
                .when(!row.detail.is_empty(), |line| line
                    .child(div().flex_1().min_w(sp(90.)).font_family(MONO_FONT).text_size(sp(10.)).text_color(p.text_dim).text_ellipsis().child(row.detail.clone())))
                .when(!state.is_empty(), |line| line
                    .child(div().text_color(if row.usage == SlotUse::Waiting { p.warn } else { p.text_dim }).child(state)))
                .when_some(intent, |line, intent| {
                    let target = role.clone();
                    // Reading some registers changes them, so those cannot be polled instead.
                    let polls = intent.read_safe();
                    line.child(button(SharedString::from(format!("data-slot-remove-{index}-{}", role.0)), "×", p)
                        .tooltip(move |window, cx| gpui_component::tooltip::Tooltip::new(if polls { "Free this slot. The watch goes on by polling." } else { "Free this slot and stop watching." }).build(window, cx))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if polls { this.free_data_slot(&target, &intent.image, &intent.name, cx) }
                            else { this.remove_symbol_watch(&target, &intent.image, &intent.name, cx) }
                        })))
                }));
        }
        if (numbered == 0 && !waiting) || !counted || count_failed {
            table = table.child(div().text_color(p.text_dim).child(self.uncounted_slots(role, core.is_some())));
        }
        if waiting && mode != CaptureMode::OnChip {
            let target = role.clone();
            table = table.child(div().flex().child(button(SharedString::from(format!("trace-apply-{}", role.0)), "Record these over SWO", p)
                .bg(p.surface_hover).text_color(p.accent)
                .on_click(cx.listener(move |this, _, _, cx| {
                    if mode == CaptureMode::Off { this.apply_trace_clocks(target.clone(), cx) }
                    else { this.select_capture_mode(target.clone(), CaptureMode::OnChip, cx) }
                }))));
        }
        table.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{data_slots, SlotUse};
    use bkpt_debug_runtime::{AppliedWatch, DataComparators, HardwareBinding, SymbolWatch};
    use serde_json::json;

    fn watch(name: &str, source: &str) -> SymbolWatch {
        serde_json::from_value(json!({"image": "app", "elf": "app.elf", "name": name, "enabled": true, "interval_ms": 100, "source": source})).unwrap()
    }
    fn last_halt() -> DataComparators {
        serde_json::from_value(json!({"total": 4, "used": 2, "free": 2, "halt_used": 1, "trace_used": 1, "trace_addressable": 4, "foreign": [3],
            "slots": [
                {"slot": 0, "owner": "hardware-trace", "purpose": "stream-value", "access": "write", "address": "0x20000000", "size": 4, "priority": 50, "lifetime": "session", "name": "app:old"},
                {"slot": 1, "owner": "data-watchpoint", "purpose": "halt", "access": "read", "address": "0x20000010", "size": 2, "priority": 100, "lifetime": "session"}
            ]})).unwrap()
    }

    #[test]
    fn every_comparator_has_one_row_and_a_running_capture_is_newer_than_the_last_halt() {
        let applied: Vec<AppliedWatch> = serde_json::from_value(json!([
            {"addr": "0x20000068", "size": 4, "function": "data-w", "name": "app:heartbeat_count", "comparator": 2, "hw_function": null, "host_filter": null}
        ])).unwrap();
        let requested = [watch("heartbeat_count", "data_write"), watch("late", "data_read"), watch("polled", "poll")];
        let rows = data_slots(Some(4), Some(&last_halt()), Some(&applied), &[], &requested);
        let seen: Vec<_> = rows.iter().map(|row| (row.number, row.usage, row.name.as_str())).collect();
        assert_eq!(seen, [
            (Some(0), SlotUse::Free, "Free"),
            (Some(1), SlotUse::Halts, "0x20000010"),
            (Some(2), SlotUse::Traced, "app:heartbeat_count"),
            (Some(3), SlotUse::Foreign, "In use by somebody else"),
            (None, SlotUse::Waiting, "app:late"),
        ]);
        assert!(rows[2].detail.contains("writes") && rows[2].detail.contains("0x20000068"));
    }

    #[test]
    fn without_a_capture_the_last_halt_counts_and_without_a_core_only_the_wishes_do() {
        let rows = data_slots(None, Some(&last_halt()), None, &[], &[]);
        assert_eq!(rows.len(), 4);
        assert_eq!((rows[0].usage, rows[0].name.as_str()), (SlotUse::Traced, "app:old"));
        let rows = data_slots(None, None, None, &[], &[watch("late", "data_access")]);
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0].number, rows[0].usage, rows[0].detail.as_str()), (None, SlotUse::Waiting, "reads and writes"));
        // A report from before the capture ended: its traces are over, what halts is still set.
        let rows = data_slots(None, Some(&last_halt()), Some(&[]), &[], &[]);
        assert_eq!((rows[0].usage, rows[1].usage), (SlotUse::Free, SlotUse::Halts));
    }

    #[test]
    fn the_places_of_the_instruction_trace_have_their_slots_also_while_swo_records() {
        let mut report = last_halt();
        report.slots.push(serde_json::from_value(json!({"slot": 2, "owner": "instruction-trace", "purpose": "record", "access": "execute",
            "address": "0x0800065c", "size": 2, "priority": 50, "lifetime": "session"})).unwrap());
        for applied in [None, Some([].as_slice())] {
            let rows = data_slots(Some(4), Some(&report), applied, &[], &[]);
            assert_eq!((rows[2].usage, rows[2].name.as_str()), (SlotUse::Placed, "Instruction trace"));
            assert!(rows[2].detail.contains("0x0800065c"));
        }
        // A user of a newer Toolkit that this version does not know is still no free slot.
        report.slots[2].owner = "something-new".into();
        let rows = data_slots(Some(4), Some(&report), None, &[], &[]);
        assert_eq!((rows[2].usage, rows[2].name.as_str()), (SlotUse::Foreign, "something-new"));
    }

    #[test]
    fn slots_that_nobody_counted_are_not_called_free() {
        let rows = data_slots(Some(2), None, None, &[], &[]);
        assert_eq!(rows.iter().map(|row| row.usage).collect::<Vec<_>>(), [SlotUse::Uncounted; 2]);
    }

    #[test]
    fn long_names_with_the_same_beginning_are_two_watches() {
        let (left, right) = ("control_loop::state_estimator::covariance_matrix_left", "control_loop::state_estimator::covariance_matrix_right");
        let short: String = format!("app:{left}").chars().take(47).collect();
        assert!(format!("app:{right}").starts_with(&short));
        let applied: Vec<AppliedWatch> = serde_json::from_value(json!([
            {"addr": "0x20000068", "size": 4, "function": "data-w", "name": short, "comparator": 0, "hw_function": null, "host_filter": null}
        ])).unwrap();
        let binding = HardwareBinding { image: "app".into(), name: left.into(), address: 0x20000068, size: 4, scalar: None };
        let requested = [watch(left, "data_write"), watch(right, "data_write")];
        let rows = data_slots(Some(2), None, Some(&applied), &[binding], &requested);
        let seen: Vec<_> = rows.iter().map(|row| (row.usage, row.belongs_to(&requested[0]), row.belongs_to(&requested[1]))).collect();
        assert_eq!(seen, [(SlotUse::Traced, true, false), (SlotUse::Uncounted, false, false), (SlotUse::Waiting, false, true)]);
    }
}
