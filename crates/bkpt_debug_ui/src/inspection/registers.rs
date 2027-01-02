// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use bkpt_debug_model::{InspectionContext, InspectionQuery, PanelId};
use bkpt_debug_runtime::Snapshot;
use std::collections::BTreeMap;

pub(crate) struct RegisterPane {
    pub secondary: PanelId,
    pub refresh_core: bool,
    pub core_read_pending: bool,
    pub split: Option<f32>,
    pub(super) general_scroll: ScrollHandle,
    pub(super) core_scroll: ScrollHandle,
    expanded_general: Option<String>,
    general: History<String>,
    pub(super) core: History<(u32, u32)>,
}

#[derive(Default)]
pub(super) struct History<T> {
    last: Option<(InspectionContext, u64, bool)>,
    values: BTreeMap<String, T>,
    pub changed: BTreeMap<String, T>,
}

impl<T: PartialEq> History<T> {
    fn observe(
        &mut self,
        context: &InspectionContext,
        generation: u64,
        recorded: bool,
        system: bool,
        values: impl Iterator<Item = (String, T)>,
    ) {
        if let Some((previous, seen, replay)) = &self.last {
            let same = *replay == recorded
                && previous.incarnation == context.incarnation
                && previous.session_id == context.session_id
                && previous.endpoint == context.endpoint
                && previous.selection.core_role == context.selection.core_role
                && previous.selection.saved_context == context.selection.saved_context
                && (system || previous.selection == context.selection)
                && previous.source_revision == context.source_revision
                && previous.artifacts == context.artifacts;
            if !same {
                self.values.clear();
                self.changed.clear();
            } else if *seen == generation {
                return;
            } else if context.stop_id != previous.stop_id {
                self.changed.clear();
            }
        }
        // Reopening a tab or reading the same halt again must not erase a change.
        let mut previous = std::mem::take(&mut self.values);
        // A backend can supply ambiguous display names. Never compare two
        // different registers just because they have the same label.
        let mut ambiguous = std::collections::BTreeSet::new();
        for (key, value) in values {
            if key.is_empty() || ambiguous.contains(&key) {
                continue;
            }
            if self.values.remove(&key).is_some() {
                ambiguous.insert(key);
                continue;
            }
            if let Some(old) = previous.remove(&key).filter(|old| old != &value) {
                self.changed.insert(key.clone(), old);
            }
            self.values.insert(key, value);
        }
        self.changed.retain(|key, _| self.values.contains_key(key));
        self.last = Some((context.clone(), generation, recorded));
    }
}

impl RegisterPane {
    pub(crate) fn reset_history(&mut self) {
        self.general = Default::default();
        self.core = Default::default();
        self.refresh_core = false;
        self.core_read_pending = false;
    }

    fn observe(&mut self, panel: PanelId, snapshot: &Snapshot) {
        for id in [panel, self.secondary] {
            let Some(PanelStatus::Ready { context, data }) =
                snapshot.panels.get(&id).map(|s| s.status())
            else {
                continue;
            };
            let Some(&generation) = snapshot.inspection_generations.get(&id) else {
                continue;
            };
            match data {
                InspectionData::Registers(values) => self.general.observe(
                    context,
                    generation,
                    snapshot.recorded_mode,
                    false,
                    values.iter().map(|r| (r.name.clone(), r.value.clone())),
                ),
                InspectionData::SystemRegisters(bank) => {
                    // A coalesced busy snapshot can still carry the last
                    // pre-write bank. Only a new, fenced read consumes the ack.
                    if self.core_read_pending {
                        self.refresh_core = false;
                        self.core_read_pending = false;
                    }
                    self.core.observe(
                        context,
                        generation,
                        snapshot.recorded_mode,
                        true,
                        bank.registers
                            .iter()
                            .map(|r| (r.name.clone(), (r.address, r.value))),
                    );
                }
                _ => {}
            }
        }
    }
}

struct RegisterResize(EntityId, PanelId);

impl DebugWorkspace {
    pub(crate) fn observe_registers(&mut self, visible: &[PanelInstance], snapshot: &Snapshot) {
        for lane in visible.iter().filter(|p| p.kind == PanelKind::Registers) {
            let Some(input) = self.live.inputs.get(&lane.id) else {
                continue;
            };
            let Some(pane) = self.live.registers.get_mut(&lane.id) else {
                continue;
            };
            pane.observe(lane.id, snapshot);
            let role = &input.selection.core_role;
            let previous = self
                .live
                .snapshot
                .faults
                .get(role)
                .and_then(|s| s.configuration.as_ref());
            let current = snapshot
                .faults
                .get(role)
                .and_then(|s| s.configuration.as_ref());
            // Confirmed writes do not advance the stop number. Keep the read due
            // across a busy snapshot, even if the pending notification coalesced.
            if let Some(current) = current {
                if previous.is_none_or(|old| !std::sync::Arc::ptr_eq(old, current)) {
                    pane.refresh_core = true;
                    pane.core_read_pending = false;
                }
            }
        }
    }

    fn register_pane(&mut self, panel: PanelId) -> &mut RegisterPane {
        self.live
            .registers
            .entry(panel)
            .or_insert_with(|| RegisterPane {
                secondary: self.presentations.inspector_id(),
                split: None,
                general_scroll: ScrollHandle::new(),
                core_scroll: ScrollHandle::new(),
                expanded_general: None,
                refresh_core: false,
                core_read_pending: false,
                general: Default::default(),
                core: Default::default(),
            })
    }

    pub(crate) fn refresh_registers(
        &mut self,
        panel: PanelId,
        core_only: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(input) = self.live.inputs.get(&panel) else {
            return;
        };
        let available = self.system_registers_available(input);
        let core = input.core_registers && available;
        let selection = input.selection.clone();
        let pane = self.register_pane(panel);
        pane.core_read_pending = available;
        pane.refresh_core &= available;
        let secondary = pane.secondary;
        // Keep both baselines current while the Registers lane is visible, even
        // when only one bank is displayed. Each read has its own intent fence.
        let (general_id, core_id) = if core {
            (secondary, panel)
        } else {
            (panel, secondary)
        };
        if !core_only {
            self.inspect_at(
                general_id,
                selection.clone(),
                InspectionQuery::Registers,
                cx,
            );
        }
        if available {
            self.inspect_at(core_id, selection, InspectionQuery::SystemRegisters, cx);
        } else {
            self.live.intents.hide(secondary);
            self.live.snapshot.panels.remove(&secondary);
        }
        if self.recordings.active() {
            if let Some(pane) = self.live.registers.get_mut(&panel) {
                pane.observe(panel, &self.live.snapshot);
            }
        }
    }

    pub(super) fn register_tabs(
        &self,
        panel: PanelInstance,
        input: &crate::live::PaneInput,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let split = self
            .live
            .registers
            .get(&panel.id)
            .is_some_and(|pane| pane.split.is_some());
        let mut tabs = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(sp(4.))
            .p(sp(2.))
            .flex_shrink_0();
        for (label, core, both) in [
            ("General", false, false),
            ("Core", true, false),
            ("Split", false, true),
        ] {
            let selected = input.core_registers == core && split == both;
            tabs = tabs.child(
                button(
                    SharedString::from(format!("registers-{}-{label}", panel.id.0)),
                    label,
                    p,
                )
                .when(selected, |tab| {
                    tab.bg(p.accent_soft).font_weight(FontWeight::SEMIBOLD)
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    if selected {
                        return;
                    }
                    if let Some(input) = this.live.inputs.get_mut(&panel.id) {
                        input.core_registers = core;
                        this.register_pane(panel.id).split = both.then_some(0.5);
                        this.refresh(panel, cx);
                        cx.notify();
                    }
                })),
            );
        }
        tabs
    }

    pub(super) fn split_registers(
        &self,
        panel: PanelInstance,
        input: &crate::live::PaneInput,
        secondary: PanelId,
        fraction: f32,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let owner = cx.entity_id();
        let lane = panel.id;
        let column = |label: &'static str, rows: AnyElement| {
            div()
                .flex()
                .flex_col()
                .min_w_0()
                .min_h_0()
                .overflow_hidden()
                .child(
                    div()
                        .px(sp(4.))
                        .text_color(p.text_dim)
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(label),
                )
                .child(rows)
        };
        div()
            .id(("register-split", lane.0))
            .flex()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .on_drag_move(
                cx.listener(move |this, event: &DragMoveEvent<RegisterResize>, _, cx| {
                    let drag = event.drag(cx);
                    if drag.0 != owner || drag.1 != lane {
                        return;
                    }
                    if let Some(fraction) = this
                        .live
                        .registers
                        .get_mut(&lane)
                        .and_then(|pane| pane.split.as_mut())
                    {
                        let x = f32::from(event.event.position.x - event.bounds.origin.x);
                        *fraction =
                            (x / f32::from(event.bounds.size.width).max(1.)).clamp(0.1, 0.9);
                        cx.notify();
                    }
                }),
            )
            .child(
                column("General", self.inspection_rows(panel, input, lane, p, cx))
                    .w(relative(fraction)),
            )
            .child(va_gpui_kit::divider::divider_with_selector(
                ("register-divider", lane.0),
                Some(format!("register-divider-{}", lane.0)),
                true,
                RegisterResize(owner, lane),
                p,
            ))
            .child(column("Core", self.inspection_rows(panel, input, secondary, p, cx)).flex_1())
    }
}

fn hex_digits(value: &str) -> Option<&str> {
    let hex = value
        .strip_prefix("0x")
        .or_else(|| value.strip_prefix("0X"))?;
    (!hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit())).then_some(hex)
}

// The register protocol carries text, including values wider than a host word.
fn changed_bits<'a>(before: &'a str, after: &'a str) -> impl Iterator<Item = (usize, u8)> + 'a {
    fn digits(s: &str) -> impl Iterator<Item = u8> + '_ {
        s.bytes()
            .rev()
            .map(|b| (b as char).to_digit(16).unwrap_or_default() as u8)
            .chain(std::iter::repeat(0))
    }
    digits(before)
        .zip(digits(after))
        .take(before.len().max(after.len()))
        .enumerate()
        .flat_map(|(index, (old, new))| {
            (0..4).filter_map(move |bit| {
                ((old ^ new) & (1 << bit) != 0).then_some((index * 4 + bit, (new >> bit) & 1))
            })
        })
}

fn field_label(field: &bkpt_debug_model::RegisterField, previous: Option<u64>) -> (String, bool) {
    let low = field.low;
    let mask = u64::MAX >> (64 - field.bits);
    let old = previous.map(|word| (word >> low) & mask).filter(|v| *v != field.value);
    let range = if field.bits == 1 {
        format!("[{low}]")
    } else {
        format!("[{}:{low}]", low + field.bits - 1)
    };
    let display = |value: u64| {
        if field.bits == 1 { value.to_string() } else { format!("0x{value:X}") }
    };
    let transition = old.map(|value| format!("{} → ", display(value))).unwrap_or_default();
    (format!("{range} {} = {transition}{}", field.name, display(field.value)), old.is_some())
}

impl DebugWorkspace {
    pub(super) fn general_register_row(
        &self,
        panel: PanelId,
        index: usize,
        value: &bkpt_debug_model::Register,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let pane = self.live.registers.get(&panel);
        let previous = pane.and_then(|pane| pane.general.changed.get(&value.name));
        let bits = previous
            .and_then(|old| hex_digits(old))
            .zip(hex_digits(&value.value));
        let changed = bits.map_or(previous.is_some(), |(old, new)| {
            changed_bits(old, new).next().is_some()
        });
        let expandable = changed || !value.fields.is_empty();
        let expanded =
            expandable && pane.and_then(|p| p.expanded_general.as_ref()) == Some(&value.name);
        let name = value.name.clone();
        let selector = SharedString::from(format!("general-word-{}-{name}", panel.0));
        let row = div()
            .id(("general-register", index))
            .debug_selector(move || selector.to_string())
            .flex()
            .font_family(MONO_FONT)
            .whitespace_nowrap()
            .when(changed, |row| {
                row.bg(p.warn_soft)
                    .text_color(p.warn)
                    .font_weight(FontWeight::SEMIBOLD)
            })
            .when(expandable, |row| {
                row.cursor_pointer()
                    .hover(|style| style.bg(p.surface_hover))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(pane) = this.live.registers.get_mut(&panel) {
                            pane.expanded_general = (!expanded).then(|| name.clone());
                            cx.notify();
                        }
                    }))
            })
            .child(div().w(sp(12.)).child(if expanded {
                "▾"
            } else if expandable {
                "›"
            } else {
                ""
            }))
            .child(
                div()
                    .w(sp(58.))
                    .when(!changed, |d| d.text_color(p.text_dim))
                    .child(value.name.clone()),
            )
            .child(value.value.clone());
        let mut body = div().flex().flex_col().flex_shrink_0().child(row);
        if expanded {
            if let Some(old) = previous {
                body = body.child(
                    div()
                        .pl(sp(12.))
                        .text_color(p.text_dim)
                        .child(format!("Previous view {old}")),
                );
            }
            let old = previous.and_then(|raw| bkpt_debug_runtime::register_word(raw));
            if !value.fields.is_empty() {
                let mut details = crate::fault_analyzer::card(p);
                for field in &value.fields {
                    let id = format!("general-field-{}-{}-{}", panel.0, value.name, field.low);
                    let (label, changed) = field_label(field, old);
                    let changed_id = changed.then(|| format!("changed-{id}"));
                    details = details.child(
                        crate::fault_analyzer::register_field(label, changed_id, p)
                            .debug_selector(move || id)
                            .child(div().text_color(p.text_dim).child(field.text.clone())),
                    );
                }
                body = body.child(details);
            }
            if let Some((before, after)) = bits {
                for (bit, new) in changed_bits(before, after) {
                    if old.is_some() && value.fields.iter().any(|f| f.bits == 1 && f.low as usize == bit) {
                        continue;
                    }
                    let id = format!("general-bit-{}-{}-{bit}", panel.0, value.name);
                    body = body.child(
                        div()
                            .debug_selector(move || id)
                            .pl(sp(12.))
                            .bg(p.warn_soft)
                            .text_color(p.warn)
                            .font_family(MONO_FONT)
                            .child(format!("[{bit}] {} → {new}", new ^ 1)),
                    );
                }
            }
        }
        body
    }
}

#[cfg(test)]
mod tests {
    use super::{changed_bits, History, InspectionContext, InspectionData, PanelStatus, Snapshot};
    use crate::{DebugWorkspace, PanelKind};
    use bkpt_debug_model as m;
    use gpui::{AppContext, Context, Entity, IntoElement, Render, TestAppContext, VisualTestContext, Window};

    fn context(role: &str, endpoint: &str, stop_id: u64) -> InspectionContext {
        InspectionContext {
            incarnation: 1,
            session_id: "test".into(),
            endpoint: endpoint.into(),
            selection: m::Selection {
                core_role: role.into(),
                image_id: None,
                frame: 0,
                saved_context: None,
            },
            state_revision: stop_id,
            stop_id,
            source_revision: 1,
            artifacts: Default::default(),
        }
    }

    #[test]
    fn compare_only_the_same_register_context_and_keep_changes_through_rereads() {
        let mut history = History::default();
        let mut halt = context("left", "ap3", 1);
        let sample = |n| std::iter::once(("r0".into(), n));
        history.observe(&halt, 1, false, false, sample(3));
        assert!(history.changed.is_empty());
        halt.stop_id += 1;
        history.observe(&halt, 2, false, false, sample(4));
        history.observe(&halt, 3, false, false, sample(4));
        assert_eq!(history.changed["r0"], 3);
        halt.stop_id += 1;
        history.observe(&halt, 4, false, false, sample(4));
        assert!(history.changed.is_empty());
        halt.endpoint = "ap0".into();
        history.observe(&halt, 5, false, false, sample(2));
        assert!(history.changed.is_empty());
        halt.incarnation += 1;
        history.observe(&halt, 6, false, false, sample(1));
        assert!(history.changed.is_empty());
        history.observe(&halt, 7, true, false, sample(0));
        assert!(history.changed.is_empty());
        halt.selection.frame = 3;
        history.observe(&halt, 8, true, true, sample(5));
        assert_eq!(history.changed["r0"], 0);
        halt.selection.frame = 0;
        halt.stop_id += 1;
        history.observe(&halt, 9, true, true, sample(7));
        assert_eq!(history.changed["r0"], 5);
        history.observe(
            &halt,
            10,
            true,
            false,
            [("r0".into(), 0), ("r0".into(), 3)].into_iter(),
        );
        assert!(history.changed.is_empty());
        assert_eq!(
            changed_bits("10000000000000000", "2").collect::<Vec<_>>(),
            [(1, 1), (64, 0)]
        );
    }

    #[test]
    fn cleared_flags_and_wide_register_transitions_keep_their_meaning() {
        let mut field = m::RegisterField {
            name: "V".into(), low: 28, bits: 1, value: 0, text: "Overflow flag".into(),
        };
        assert_eq!(super::field_label(&field, Some(0xf9000000)), ("[28] V = 1 → 0".into(), true));
        assert_eq!(super::field_label(&field, None), ("[28] V = 0".into(), false));
        field.name = "EXC_RETURN".into();
        field.low = 0;
        field.bits = 32;
        field.value = 0xfffffffd;
        assert_eq!(super::field_label(&field, Some(0x08000201)),
            ("[31:0] EXC_RETURN = 0x8000201 → 0xFFFFFFFD".into(), true));
    }

    struct Compare(Entity<DebugWorkspace>);
    impl Render for Compare {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let palette = va_gpui_kit::theme::current_palette(cx);
            self.0.update(cx, |ws, cx| {
                ws.inputs(window, cx);
                ws.comparison(PanelKind::Registers.primary(), &palette, cx)
            })
        }
    }

    #[gpui::test]
    fn split_keeps_each_core_and_highlights_setting_and_clearing_a_catch(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let ws = cx.new(|_| {
            let mut ws = DebugWorkspace::new();
            let mut setup = bkpt_debug_runtime::config::Setup::draft(std::env::temp_dir());
            let mut peer = setup.session.cores[0].clone();
            peer.role = "radio".into();
            setup.session.cores.insert(0, peer);
            ws.live.setup = Some(setup);
            ws.layout.open(PanelKind::Registers.primary(), true);
            ws
        });
        let window = cx.add_window({
            let ws = ws.clone();
            move |window, cx| {
                ws.update(cx, |ws, cx| {
                    ws.inputs(window, cx);
                    ws.set_presentation(
                        PanelKind::Registers,
                        crate::CorePresentation::SideBySide,
                        cx,
                    );
                });
                let view = cx.new(|_| Compare(ws));
                gpui_component::Root::new(view, window, cx)
            }
        });
        let mut visual = VisualTestContext::from_window(window.into(), cx);
        let bounds = |v: &mut VisualTestContext, selector: &str| {
            v.update(|w, cx| {
                w.refresh();
                w.draw(cx).clear(cx);
                w.debug_element_bounds(selector).expect(selector)
            })
        };
        let click = |v: &mut VisualTestContext, id: &str| {
            let point = bounds(v, id).center();
            v.simulate_click(point, Default::default());
        };
        let lanes = ws.read_with(cx, |ws, _| {
            ws.presentations.views[&PanelKind::Registers].visible()
        });
        assert_eq!(lanes.len(), 2);
        for lane in &lanes {
            click(&mut visual, &format!("registers-{}-Split", lane.id.0));
        }
        let sample = |ws: &mut DebugWorkspace, generation, bus: bool| {
            let mut snapshot = Snapshot::default();
            for lane in &lanes {
                let role = &ws.live.inputs[&lane.id].selection.core_role;
                let app = role.0 == "application";
                let context = context(&role.0, if app { "ap0" } else { "ap3" }, 7);
                // Arm DDI 0403E.e C1.6.5, DEMCR.VC_BUSERR and VC_HARDERR.
                let data = InspectionData::SystemRegisters(m::SystemRegisters {
                    core: "Cortex-M4".into(),
                    profile: "armv7-m".into(),
                    security: false,
                    fpu: true,
                    registers: vec![m::SystemRegister {
                        name: "DEMCR".into(),
                        group: "Debug".into(),
                        address: 0xe000edfc,
                        value: 0x400 | if bus && app { 0x100 } else { 0 },
                    }],
                });
                let mut general = vec![m::Register {
                    name: "r0".into(),
                    value: if generation > 1 && !app { "0x1" } else { "0x0" }.into(),
                    fields: vec![],
                }];
                let old = app && generation == 1;
                general.push(m::Register {
                    name: "xpsr".into(),
                    value: if old { "0xf9000000" } else { "0x69000000" }.into(),
                    fields: vec![
                        m::RegisterField { name: "V".into(), low: 28, bits: 1,
                            value: u64::from(old), text: "Overflow flag".into() },
                        m::RegisterField { name: "N".into(), low: 31, bits: 1,
                            value: u64::from(old), text: "Negative flag".into() },
                    ],
                });
                let general = InspectionData::Registers(general);
                for (id, data) in [
                    (lane.id, general),
                    (ws.live.registers[&lane.id].secondary, data),
                ] {
                    snapshot.inspection_generations.insert(id, generation);
                    snapshot.panels.insert(
                        id,
                        m::PanelState::observed(
                            context.selection.clone(),
                            PanelStatus::Ready {
                                context: context.clone(),
                                data,
                            },
                        ),
                    );
                }
            }
            ws.observe_registers(&lanes, &snapshot);
            ws.live.snapshot = snapshot;
        };
        ws.update(cx, |ws, _| {
            sample(ws, 1, false);
            let mut ack = ws.live.snapshot.clone();
            let mut state = bkpt_debug_runtime::FaultState::default();
            state.configuration = Some(std::sync::Arc::new(
                serde_json::from_value(serde_json::json!({
                    "requested":["bus"], "supported":["bus"], "enabled":["bus"],
                    "enabled_classes":["bus"], "supported_classes":["bus"]
                }))
                .unwrap(),
            ));
            ack.faults.insert("application".into(), state);
            ws.observe_registers(&lanes, &ack);
            assert!(!ws.live.registers[&lanes[0].id].refresh_core);
            assert!(ws.live.registers[&lanes[1].id].refresh_core);
            ack.busy = Some("Configuring instruction history".into());
            ws.live.snapshot = ack.clone();
            ack.busy = None;
            ws.observe_registers(&lanes, &ack);
            assert!(ws.live.registers[&lanes[1].id].refresh_core);
            ws.live.registers.get_mut(&lanes[1].id).unwrap().core_read_pending = true;
            sample(ws, 2, true);
            assert!(!ws.live.registers[&lanes[1].id].refresh_core);
        });
        for lane in &lanes {
            let id = lane.id.0;
            let divider = bounds(&mut visual, &format!("register-divider-{id}"));
            assert!(
                bounds(&mut visual, &format!("general-word-{id}-r0"))
                    .center()
                    .x
                    < divider.center().x
            );
            assert!(
                bounds(&mut visual, &format!("core-word-{id}-DEMCR"))
                    .center()
                    .x
                    > divider.center().x
            );
        }
        for lane in &lanes {
            let id = lane.id.0;
            click(&mut visual, &format!("general-word-{id}-xpsr"));
            for bit in [28, 31] {
                let field = format!("general-field-{id}-xpsr-{bit}");
                bounds(&mut visual, &field);
                visual.update(|w, _| {
                    assert_eq!(w.debug_element_bounds(&format!("changed-{field}")).is_some(),
                        lane.id == lanes[1].id);
                    assert!(w.debug_element_bounds(&format!("general-bit-{id}-xpsr-{bit}")).is_none());
                });
            }
        }
        click(&mut visual, &format!("general-word-{}-r0", lanes[0].id.0));
        bounds(&mut visual, &format!("general-bit-{}-r0-0", lanes[0].id.0));
        click(&mut visual, &format!("core-word-{}-DEMCR", lanes[1].id.0));
        bounds(&mut visual, "changed-field-application-DEMCR-VC_BUSERR");
        visual.update(|w, _| {
            assert!(
                w.debug_element_bounds("changed-field-application-DEMCR-VC_HARDERR")
                    .is_none()
            )
        });
        ws.update(cx, |ws, _| {
            sample(ws, 3, false);
            assert!(ws.live.registers[&lanes[0].id].core.changed.is_empty());
            assert_eq!(
                ws.live.registers[&lanes[1].id].core.changed["DEMCR"].1,
                0x500
            );
        });
        bounds(&mut visual, "changed-field-application-DEMCR-VC_BUSERR");
    }
}
