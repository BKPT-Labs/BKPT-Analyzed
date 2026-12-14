// SPDX-License-Identifier: GPL-3.0-or-later
use crate::{DebugWorkspace, PanelInstance, PanelKind, workspace::button};
use bkpt_debug_model::{self as m, InspectionContext, InspectionData, PanelId, PanelStatus};
use bkpt_debug_runtime::{
    Command, DebugActor, HaltContext, Symbol, SymbolContext, ValueAction, ValueOutcome,
    ValueRequest,
};
use gpui::{prelude::*, *};
use gpui_component::{
    input::{Input, InputEvent, InputState},
    tooltip::Tooltip,
};
use va_gpui_kit::theme::{MONO_FONT, Palette, sp};

const PAGE: u64 = 128;

struct Pin {
    parent: PanelId,
    read: PanelId,
    symbol: Symbol,
    catalog: SymbolContext,
    offset: u64,
    requested: Option<HaltContext>,
}

fn page(address: u32, size: u64, offset: u64) -> Option<(u64, u32)> {
    let start = u64::from(address);
    if size == 0 || start.checked_add(size - 1)? > u64::from(u32::MAX) || offset >= size {
        return None;
    }
    Some((start + offset, (size - offset).min(PAGE) as u32))
}

#[derive(Default)]
pub(crate) struct MemoryView {
    pins: Vec<Pin>,
    bits: std::collections::BTreeSet<PanelId>,
    pub(super) editor: Option<ByteEditor>,
    feedback: std::collections::BTreeMap<PanelId, String>,
}
impl MemoryView {
    pub(super) fn owns(&self, parent: PanelId, read: PanelId) -> bool {
        self.pins
            .iter()
            .any(|p| p.parent == parent && p.read == read)
    }
}
pub(super) struct ByteEditor {
    parent: PanelId,
    read: PanelId,
    context: InspectionContext,
    address: u32,
    bit: Option<u8>,
    input: Entity<InputState>,
    _events: Subscription,
    ticket: Option<u64>,
    error: Option<String>,
}

impl DebugWorkspace {
    pub(crate) fn pin_memory_symbol(
        &mut self,
        catalog: &SymbolContext,
        symbol: &Symbol,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if symbol.size == 0 {
            let address = if catalog.current(self.live.snapshot.connection.as_ref())
                && catalog.session.is_some()
            {
                format!("0x{:08X}", symbol.address)
            } else {
                symbol.name.clone()
            };
            self.browse_memory(&catalog.role, &symbol.image_id, address, window, cx);
            return;
        }
        self.reveal_panel(PanelKind::Memory, cx);
        self.inputs(window, cx);
        self.select_view_core(PanelKind::Memory, catalog.role.clone(), cx);
        let Some(parent) = self
            .presentations
            .views
            .get(&PanelKind::Memory)
            .and_then(|v| v.slots.iter().find(|(role, _)| *role == catalog.role))
            .map(|(_, p)| p.id)
        else {
            return;
        };
        if let Some(pin) = self.live.memory.pins.iter_mut().find(|p| {
            p.parent == parent
                && p.catalog == *catalog
                && p.symbol.name == symbol.name
                && p.symbol.image_id == symbol.image_id
                && p.symbol.address == symbol.address
                && p.symbol.elf == symbol.elf
        }) {
            pin.requested = None;
        } else {
            let read = self.presentations.inspector_id();
            self.live.memory.pins.push(Pin {
                parent,
                read,
                catalog: catalog.clone(),
                symbol: symbol.clone(),
                offset: 0,
                requested: None,
            });
        }
        self.sync_memory_pins(cx);
        cx.notify();
    }

    pub(super) fn refresh_recorded_memory(&mut self, cx: &mut Context<Self>) {
        if !self.recordings.preserve_inspectors {
            for pin in &mut self.live.memory.pins {
                pin.requested = None;
            }
        }
        self.live.memory.editor = None;
        self.sync_memory_pins(cx);
    }

    pub(crate) fn sync_memory_pins(&mut self, cx: &mut Context<Self>) {
        if self.live.memory.pins.is_empty() {
            return;
        }
        let visible = self.visible_lanes();
        let connection = self.live.snapshot.connection.as_ref();
        let mut commands = Vec::new();
        let mut closed = Vec::new();
        for pin in &mut self.live.memory.pins {
            let allowed = self.recordings.active()
                || self
                    .live
                    .inputs
                    .get(&pin.parent)
                    .is_some_and(|i| i.allow_side_effects);
            let current = connection
                .filter(|_| {
                    allowed
                        && pin.catalog.current(connection)
                        && visible.iter().any(|p| p.id == pin.parent)
                })
                .and_then(|c| HaltContext::capture(c, &pin.catalog.role));
            if current.is_none() {
                if pin.requested.take().is_some() {
                    closed.push(pin.read);
                }
                continue;
            }
            if current == pin.requested || self.live.snapshot.busy.is_some() {
                continue;
            }
            let Some((address, length)) = page(pin.symbol.address, pin.symbol.size, pin.offset)
            else {
                continue;
            };
            let selection = m::Selection {
                core_role: pin.catalog.role.clone(),
                image_id: Some(pin.symbol.image_id.as_str().into()),
                frame: 0,
                saved_context: None,
            };
            let generation = self.live.intents.begin(pin.read, selection.clone());
            pin.requested = current;
            self.live.snapshot.panels.remove(&pin.read);
            commands.push(Command::InspectAt {
                panel: pin.read,
                selection,
                generation,
                query: m::InspectionQuery::Memory {
                    address,
                    length,
                    allow_side_effects: allowed,
                },
            });
        }
        for read in closed {
            self.close_variable_read(read, cx);
        }
        for command in commands {
            self.command(command, cx);
        }
    }

    pub(super) fn close_memory_lane(
        &mut self,
        parent: PanelId,
        discard: bool,
        cx: &mut Context<Self>,
    ) {
        if self
            .live
            .memory
            .editor
            .as_ref()
            .is_some_and(|e| e.parent == parent)
        {
            self.live.memory.editor = None;
        }
        let reads: Vec<_> = self
            .live
            .memory
            .pins
            .iter_mut()
            .filter(|p| p.parent == parent)
            .filter_map(|p| p.requested.take().map(|_| p.read))
            .collect();
        for read in reads {
            self.close_variable_read(read, cx);
        }
        if discard {
            self.live.memory.pins.retain(|p| p.parent != parent);
            self.live.memory.bits.remove(&parent);
            self.live.memory.feedback.remove(&parent);
        }
    }

    fn change_pin(&mut self, read: PanelId, offset: Option<u64>, cx: &mut Context<Self>) {
        self.close_variable_read(read, cx);
        if self
            .live
            .memory
            .editor
            .as_ref()
            .is_some_and(|e| e.read == read)
        {
            self.live.memory.editor = None;
        }
        if let Some(offset) = offset {
            if let Some(pin) = self.live.memory.pins.iter_mut().find(|p| p.read == read) {
                pin.offset = offset;
                pin.requested = None;
            }
            self.sync_memory_pins(cx);
        } else {
            self.live.memory.pins.retain(|p| p.read != read);
        }
        cx.notify();
    }

    fn can_edit_memory(&self, context: &InspectionContext) -> bool {
        let s = &self.live.snapshot;
        !self.recordings.active()
            && !s.needs_refresh
            && s.busy.is_none()
            && s.control.driver == DebugActor::Human
            && s.connection.as_ref().is_some_and(|c| c.synchronized())
            && bkpt_debug_runtime::replay::context_current(s, context)
            && s.controls
                .cores
                .get(&context.selection.core_role)
                .is_none_or(|c| c.pending.is_none() && !c.needs_refresh)
            && s.toolkit_operations
                .iter()
                .any(|op| op.name == "memory.write")
    }

    fn open_byte(
        &mut self,
        parent: PanelId,
        read: PanelId,
        context: InspectionContext,
        address: u32,
        byte: u8,
        bit: Option<u8>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_edit_memory(&context)
            || self
                .live
                .memory
                .editor
                .as_ref()
                .is_some_and(|e| e.ticket.is_some())
        {
            return;
        }
        let text = bit.map_or_else(|| format!("{byte:02X}"), |b| ((byte >> b) & 1).to_string());
        let input = cx.new(|cx| InputState::new(window, cx).default_value(text));
        let events = cx.subscribe_in(&input, window, |this, _, event: &InputEvent, _, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.write_byte(cx);
            }
        });
        let focus = input.focus_handle(cx);
        focus.focus(window, cx);
        window.on_next_frame(move |window, cx| {
            if focus.is_focused(window) {
                focus.dispatch_action(&gpui_component::input::SelectAll, window, cx);
            }
        });
        self.live.memory.editor = Some(ByteEditor {
            parent,
            read,
            context,
            address,
            bit,
            input,
            _events: events,
            ticket: None,
            error: None,
        });
        cx.notify();
    }

    fn write_byte(&mut self, cx: &mut Context<Self>) {
        let Some(e) = &self.live.memory.editor else {
            return;
        };
        if e.ticket.is_some() {
            return;
        }
        if !self.can_edit_memory(&e.context) {
            self.live.memory.editor.as_mut().unwrap().error =
                Some("The target must be halted and under your control.".into());
            cx.notify();
            return;
        }
        if self
            .live
            .inputs
            .get(&e.parent)
            .is_none_or(|i| !i.allow_side_effects)
        {
            if let Some(editor) = &mut self.live.memory.editor {
                editor.error = Some("Enable raw reads to verify the write.".into());
            }
            cx.notify();
            return;
        }
        let Some(PanelStatus::Ready {
            context,
            data: InspectionData::Memory(blocks),
        }) = self.live.snapshot.panels.get(&e.read).map(|s| s.status())
        else {
            self.live.memory.editor.as_mut().unwrap().error =
                Some("Wait for the memory read to finish, then reopen the byte.".into());
            cx.notify();
            return;
        };
        if *context != e.context
            || !blocks.iter().any(|block| {
                bkpt_debug_runtime::parse_address(&block.address)
                    .and_then(|start| u64::from(e.address).checked_sub(start))
                    .is_some_and(|offset| offset < (block.contents.len() / 2) as u64)
            })
        {
            self.live.memory.editor.as_mut().unwrap().error =
                Some("This byte changed location. Reopen it before writing.".into());
            cx.notify();
            return;
        }
        let e = self.live.memory.editor.as_mut().unwrap();
        let text = e.input.read(cx).value();
        let parsed = parse_edit(text.trim(), e.bit);
        let Some(value) = parsed else {
            e.error = Some(
                if e.bit.is_some() {
                    "Enter 0 or 1."
                } else {
                    "Enter one byte in hexadecimal (00 to FF)."
                }
                .into(),
            );
            cx.notify();
            return;
        };
        self.live.value_ticket += 1;
        let ticket = self.live.value_ticket;
        e.ticket = Some(ticket);
        let request = ValueRequest {
            ticket,
            context: e.context.clone(),
            expression: format!("0x{:08X}", e.address),
            action: ValueAction::WriteByte {
                address: e.address,
                value,
                bit: e.bit,
                allow_side_effects: self.live.inputs[&e.parent].allow_side_effects,
            },
        };
        self.command(Command::ValueAction(request), cx);
    }

    pub(super) fn finish_memory_edit(
        &mut self,
        outcome: Option<&ValueOutcome>,
        cx: &mut Context<Self>,
    ) {
        if let Some(e) = &mut self.live.memory.editor {
            if let Some(result) = outcome.filter(|o| Some(o.ticket) == e.ticket) {
                self.live.memory.feedback.insert(
                    e.parent,
                    result
                        .result
                        .as_ref()
                        .map_or_else(|s| s.clone(), |s| s.clone()),
                );
            }
            if e.ticket.is_none()
                && !bkpt_debug_runtime::replay::context_current(&self.live.snapshot, &e.context)
            {
                self.live.memory.editor = None;
            } else if let Some(result) = outcome.filter(|o| Some(o.ticket) == e.ticket) {
                if let Err(error) = &result.result {
                    e.ticket = None;
                    e.error = Some(error.clone());
                } else {
                    self.live.memory.editor = None;
                }
            }
        }
        if let Some(outcome) = outcome.filter(|o| o.values_changed) {
            for pin in &mut self.live.memory.pins {
                if pin.catalog.role == outcome.role {
                    pin.requested = None;
                }
            }
            for panel in self
                .visible_lanes()
                .into_iter()
                .filter(|p| p.kind == PanelKind::Memory)
            {
                if self.live.inputs.get(&panel.id).is_some_and(|i| {
                    i.selection.core_role == outcome.role && !i.text.read(cx).value().is_empty()
                }) && self.live.snapshot.panels.contains_key(&panel.id)
                {
                    self.refresh(panel, cx);
                }
            }
        }
    }

    pub(super) fn memory_header(
        &self,
        panel: PanelInstance,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let id = panel.id;
        let bits = self.live.memory.bits.contains(&id);
        let mut top = div().flex().flex_col().gap(sp(3.)).p(sp(6.)).child(
            div()
                .flex()
                .items_center()
                .gap(sp(8.))
                .child(
                    button(
                        ("memory-radix", id.0),
                        if bits { "Show bytes" } else { "Show bits" },
                        p,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !this.live.memory.bits.remove(&id) {
                            this.live.memory.bits.insert(id);
                        }
                        cx.notify();
                    })),
                )
                .child(
                    div()
                        .text_color(p.text_dim)
                        .child(if self.recordings.active() {
                            "Recorded memory"
                        } else if self
                            .live
                            .snapshot
                            .connection
                            .as_ref()
                            .and_then(|c| {
                                self.live
                                    .inputs
                                    .get(&id)
                                    .and_then(|i| HaltContext::capture(c, &i.selection.core_role))
                            })
                            .is_none()
                        {
                            "Halt the target to edit memory"
                        } else if self.live.snapshot.control.driver != DebugActor::Human {
                            "Take control to edit memory"
                        } else if !self
                            .live
                            .snapshot
                            .toolkit_operations
                            .iter()
                            .any(|op| op.name == "memory.write")
                        {
                            "Toolkit does not advertise memory writes"
                        } else {
                            "Double-click a byte or bit to edit"
                        }),
                ),
        );
        let mut pins = div()
            .id(("pinned-memory", id.0))
            .max_h(sp(188.))
            .overflow_y_scroll()
            .flex()
            .flex_col();
        for pin in self.live.memory.pins.iter().filter(|pin| pin.parent == id) {
            let read = pin.read;
            let mut row = div()
                .flex()
                .flex_shrink_0()
                .items_center()
                .gap(sp(5.))
                .p(sp(4.))
                .bg(p.surface)
                .child(
                    div()
                        .flex_shrink_0()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(pin.symbol.name.clone()),
                )
                .child(
                    div()
                        .text_color(p.text_dim)
                        .child(format!("{} · {} B", pin.symbol.image_id, pin.symbol.size)),
                );
            let range = page(pin.symbol.address, pin.symbol.size, pin.offset);
            let current = pin.catalog.current(self.live.snapshot.connection.as_ref())
                && pin
                    .requested
                    .as_ref()
                    .is_some_and(|h| h.current(self.live.snapshot.connection.as_ref()));
            let state = self.live.snapshot.panels.get(&read).map(|s| s.status());
            let mut cells = div()
                .id(("symbol-bytes", read.0))
                .flex_1()
                .min_w_0()
                .overflow_x_scroll()
                .flex()
                .items_center();
            let message = match (range, state) {
                (None, _) => Some("No addressable storage"),
                _ if !pin.catalog.current(self.live.snapshot.connection.as_ref()) => {
                    Some("Image changed. Send symbol again.")
                }
                (
                    Some((base, length)),
                    Some(PanelStatus::Ready {
                        context,
                        data: InspectionData::Memory(blocks),
                    }),
                ) if current => {
                    for block in blocks {
                        if let Some(start) = bkpt_debug_runtime::parse_address(&block.address) {
                            cells = cells.children(self.memory_cells(
                                id,
                                read,
                                context,
                                start,
                                &block.contents,
                                base..base + u64::from(length),
                                p,
                                cx,
                            ));
                        }
                    }
                    None
                }
                (_, Some(PanelStatus::Failed(reason) | PanelStatus::Unavailable(reason))) => {
                    Some(reason.as_str())
                }
                _ if !self.recordings.active()
                    && self
                        .live
                        .inputs
                        .get(&id)
                        .is_none_or(|i| !i.allow_side_effects) =>
                {
                    Some("Enable raw reads below")
                }
                _ if !current => Some("Waiting for a halted target"),
                _ => Some("Reading…"),
            };
            if let Some(message) = message {
                cells = cells.child(div().text_color(p.text_dim).child(message.to_owned()));
            }
            row = row.child(cells);
            if pin.symbol.size > PAGE {
                let offset = pin.offset;
                row = row.child(format!("+{offset:X}"));
                for (label, next) in [
                    ("‹", offset.checked_sub(PAGE)),
                    (
                        "›",
                        offset.checked_add(PAGE).filter(|v| *v < pin.symbol.size),
                    ),
                ] {
                    if let Some(next) = next {
                        row = row.child(
                            button(
                                SharedString::from(format!("page-{}-{label}", read.0)),
                                label,
                                p,
                            )
                            .on_click(cx.listener(
                                move |this, _, _, cx| this.change_pin(read, Some(next), cx),
                            )),
                        );
                    }
                }
            }
            pins = pins.child(
                row.child(
                    button(("unpin", read.0), "×", p)
                        .tooltip(|window, cx| Tooltip::new("Remove this symbol").build(window, cx))
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.change_pin(read, None, cx)),
                        ),
                ),
            );
        }
        top = top.child(pins);
        if let Some(message) = self.live.memory.feedback.get(&id) {
            top = top.child(div().text_color(p.text_dim).child(message.clone()));
        }
        if let Some(e) = self.live.memory.editor.as_ref().filter(|e| e.parent == id) {
            let label = format!(
                "0x{:08X}{}",
                e.address,
                e.bit.map_or(String::new(), |b| format!(" · bit {b}"))
            );
            top = top.child(
                div()
                    .flex()
                    .items_center()
                    .gap(sp(5.))
                    .child(label)
                    .child(div().w(sp(70.)).child(Input::new(&e.input)))
                    .child(
                        button(
                            ("write-byte", id.0),
                            if e.ticket.is_some() {
                                "Writing…"
                            } else {
                                "Write"
                            },
                            p,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.write_byte(cx))),
                    )
                    .child(
                        button(("cancel-byte", id.0), "Cancel", p).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.live.memory.editor = None;
                                cx.notify();
                            },
                        )),
                    ),
            );
            if e.bit.is_some() {
                top = top.child(
                    div()
                        .text_color(p.text_dim)
                        .child("Bit edits read and write the containing byte."),
                );
            }
            if let Some(error) = &e.error {
                top = top.child(div().text_color(p.danger).child(error.clone()));
            }
        }
        top
    }

    pub(super) fn memory_cells(
        &self,
        parent: PanelId,
        read: PanelId,
        context: &InspectionContext,
        start: u64,
        hex: &str,
        bounds: std::ops::Range<u64>,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let bits = self.live.memory.bits.contains(&parent);
        let writable = self.can_edit_memory(context)
            && self
                .live
                .inputs
                .get(&parent)
                .is_some_and(|i| i.allow_side_effects);
        let mut cells = Vec::new();
        for (offset, pair) in hex.as_bytes().chunks_exact(2).enumerate() {
            let Some(address) = start
                .checked_add(offset as u64)
                .filter(|a| bounds.contains(a))
                .and_then(|a| u32::try_from(a).ok())
            else {
                continue;
            };
            let Some(byte) = std::str::from_utf8(pair)
                .ok()
                .and_then(|s| u8::from_str_radix(s, 16).ok())
            else {
                continue;
            };
            let mut group = div()
                .flex()
                .flex_shrink_0()
                .px(sp(2.))
                .font_family(MONO_FONT);
            for index in 0..if bits { 8 } else { 1 } {
                let bit = bits.then_some(7 - index);
                let value =
                    bit.map_or_else(|| format!("{byte:02X}"), |b| ((byte >> b) & 1).to_string());
                let editing = self
                    .live
                    .memory
                    .editor
                    .as_ref()
                    .is_some_and(|e| e.read == read && e.address == address && e.bit == bit);
                group = group.child(
                    div()
                        .id(SharedString::from(format!(
                            "mem-{}-{address}-{index}",
                            read.0
                        )))
                        .debug_selector(move || format!("memory-cell-{}-{address}-{index}", read.0))
                        .child(value)
                        .when(editing, |d| d.bg(p.accent_soft))
                        .when(writable, |d| {
                            let context = context.clone();
                            d.cursor_pointer()
                                .hover(|s| s.bg(p.accent_soft))
                                .on_click(cx.listener(
                                    move |this, event: &ClickEvent, window, cx| {
                                        if event.click_count() == 2 {
                                            this.open_byte(
                                                parent,
                                                read,
                                                context.clone(),
                                                address,
                                                byte,
                                                bit,
                                                window,
                                                cx,
                                            );
                                        }
                                    },
                                ))
                        }),
                );
            }
            cells.push(group.into_any_element());
        }
        cells
    }
}

fn parse_edit(text: &str, bit: Option<u8>) -> Option<u8> {
    if bit.is_some() {
        return match text {
            "0" => Some(0),
            "1" => Some(1),
            _ => None,
        };
    }
    let hex = text
        .strip_prefix("0x")
        .or_else(|| text.strip_prefix("0X"))
        .unwrap_or(text);
    (hex.len() <= 2 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| u8::from_str_radix(hex, 16).ok())
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::{page, parse_edit};
    use crate::{DebugWorkspace, PanelKind};
    use gpui::{AppContext, Context, IntoElement, Render, TestAppContext, Window};

    struct Host;
    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            gpui::div()
        }
    }

    #[gpui::test]
    fn sending_two_same_named_symbols_retains_the_address_browser(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let ws = cx.new(|_| DebugWorkspace::new());
        let window = cx.add_window(|_, _| Host);
        cx.update_window(window.into(), |_, window, cx| {
            ws.update(cx, |ws, cx| {
                ws.live.setup = Some(bkpt_debug_runtime::config::Setup::draft(
                    std::env::temp_dir(),
                ));
                ws.live.snapshot = crate::agent_activity::tests::snapshot();
                let ctx = ws.catalog_context(&"application".into());
                let mut sym = bkpt_debug_runtime::Symbol {
                    name: "counter".into(),
                    size: 1,
                    address: 0x20000003,
                    r#type: "object".into(),
                    image_id: "app".into(),
                    elf: "app.elf".into(),
                    function: false,
                    section: Some("bss".into()),
                };
                ws.pin_memory_symbol(&ctx, &sym, window, cx);
                let parent = ws.live.memory.pins[0].parent;
                ws.live.inputs[&parent]
                    .text
                    .update(cx, |i, cx| i.set_value("0x20001000", window, cx));
                sym.address += 8;
                sym.size = 4;
                ws.pin_memory_symbol(&ctx, &sym, window, cx);
                ws.pin_memory_symbol(&ctx, &sym, window, cx);
                assert_eq!(ws.live.memory.pins.len(), 2);
                assert_eq!(
                    ws.live
                        .memory
                        .pins
                        .iter()
                        .map(|p| (p.symbol.address, p.symbol.size))
                        .collect::<Vec<_>>(),
                    [(0x20000003, 1), (0x2000000b, 4)]
                );
                assert_eq!(
                    ws.live.inputs[&parent].text.read(cx).value().as_str(),
                    "0x20001000"
                );
                assert!(!ws.live.inputs[&parent].allow_side_effects);
                assert!(ws.live.memory.pins.iter().all(|p| p.requested.is_none()));
                ws.close_lane(
                    crate::PanelInstance {
                        id: parent,
                        kind: PanelKind::Memory,
                    },
                    true,
                    cx,
                );
                assert!(ws.live.memory.pins.is_empty());
            })
        })
        .unwrap();
    }
    struct PanelFixture(gpui::Entity<DebugWorkspace>, PanelKind);

    impl Render for PanelFixture {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            use gpui::ParentElement;
            let palette = va_gpui_kit::theme::current_palette(cx);
            gpui::div().child(self.0.update(cx, |ws, cx| {
                let panel = ws.presentations.views[&self.1].slots[0].1;
                ws.inspection(panel, &palette, cx)
            }))
        }
    }

    #[gpui::test]
    fn double_click_opens_the_rendered_bit_and_byte(cx: &mut TestAppContext) {
        use bkpt_debug_model as m;
        use gpui::{MouseButton, MouseDownEvent, MouseUpEvent};
        cx.update(gpui_component::init);
        let ws = cx.new(|_| DebugWorkspace::new());
        let setup_window = cx.add_window(|_, _| Host);
        let (parent,read) = cx.update_window(setup_window.into(), |_,window,cx| ws.update(cx, |ws,cx| {
            ws.live.setup = Some(bkpt_debug_runtime::config::Setup::draft(std::env::temp_dir()));
            ws.live.snapshot = crate::agent_activity::tests::snapshot();
            ws.live.snapshot.toolkit_operations = std::sync::Arc::new(vec![serde_json::from_value(serde_json::json!({
                "name":"memory.write","introduced":"1","scope":"core","requires_session":true,"requires_halt":true,
                "effect":"write_memory","description":"","arguments":{},"result":{}
            })).unwrap()]);
            let context = ws.catalog_context(&"application".into());
            let symbol = bkpt_debug_runtime::Symbol {name:"g_trigger".into(),size:4,address:0x20000003,r#type:"object".into(),image_id:"app".into(),elf:"app.elf".into(),function:false,section:Some("bss".into())};
            ws.pin_memory_symbol(&context,&symbol,window,cx);
            let pin = &ws.live.memory.pins[0];
            let (parent,read) = (pin.parent,pin.read);
            ws.live.inputs.get_mut(&parent).unwrap().allow_side_effects = true;
            ws.sync_memory_pins(cx);
            let halt = ws.live.memory.pins[0].requested.as_ref().unwrap();
            let selection = m::Selection{core_role:halt.role.clone(),image_id:Some("app".into()),frame:0,saved_context:None};
            let context = m::InspectionContext{incarnation:halt.incarnation,session_id:halt.session.clone(),endpoint:halt.endpoint.clone(),selection:selection.clone(),state_revision:halt.state_revision,stop_id:halt.stop_id,source_revision:1,artifacts:context.identities};
            let data = m::InspectionData::Memory(vec![m::MemoryBlock{address:"0x20000003".into(),contents:"a5000000ff".into(),symbol:None,image_id:None}]);
            ws.live.snapshot.panels.insert(read,m::PanelState::observed(selection, m::PanelStatus::Ready{context,data}));
            (parent,read)
        })).unwrap();
        let content = cx.new(|_| PanelFixture(ws.clone(), PanelKind::Memory));
        let window = cx.add_window(move |w, cx| gpui_component::Root::new(content, w, cx));
        for bit in [None, Some(3)] {
            if bit.is_some() {
                ws.update(cx, |ws, _| {
                    ws.live.memory.bits.insert(parent);
                });
            }
            let index = bit.map_or(0, |b| 7 - b);
            let pos = cx
                .update_window(window.into(), |_, w, cx| {
                    w.refresh();
                    w.draw(cx).clear(cx);
                    assert!(
                        w.debug_element_bounds(&format!(
                            "memory-cell-{}-{}-0",
                            read.0, 0x20000007u32
                        ))
                        .is_none()
                    );
                    w.debug_element_bounds(&format!(
                        "memory-cell-{}-{}-{index}",
                        read.0, 0x20000003u32
                    ))
                    .unwrap()
                    .center()
                })
                .unwrap();
            let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
            visual.simulate_event(MouseDownEvent {
                position: pos,
                modifiers: Default::default(),
                button: MouseButton::Left,
                click_count: 2,
                first_mouse: false,
            });
            visual.simulate_event(MouseUpEvent {
                position: pos,
                modifiers: Default::default(),
                button: MouseButton::Left,
                click_count: 2,
            });
            ws.read_with(cx, |ws, cx| {
                let edit = ws
                    .live
                    .memory
                    .editor
                    .as_ref()
                    .expect("double click opened an editor");
                assert_eq!((edit.address, edit.bit), (0x20000003, bit));
                assert_eq!(
                    edit.input.read(cx).value().as_str(),
                    if bit.is_some() { "0" } else { "A5" }
                );
            });
        }
    }

    #[test]
    fn symbol_pages_end_at_the_last_owned_byte() {
        assert_eq!(page(0x2001, 1, 0), Some((0x2001, 1)));
        assert_eq!(page(0x2001, 19, 16), Some((0x2011, 3)));
        assert_eq!(page(0x2001, 256, 0), Some((0x2001, 128)));
        assert_eq!(page(0x2001, 130, 128), Some((0x2081, 2)));
        assert_eq!(page(0x2001, 0, 0), None);
        assert_eq!(page(u32::MAX, 2, 0), None);
        assert_eq!(page(u32::MAX, 1, 0), Some((u32::MAX.into(), 1)));
    }
    #[test]
    fn edits_use_the_displayed_field_width() {
        assert_eq!(parse_edit("0xff", None), Some(255));
        assert_eq!(parse_edit("100", None), None);
        assert_eq!(parse_edit("10", Some(3)), None);
        assert_eq!(parse_edit("1", Some(7)), Some(1));
    }
}
