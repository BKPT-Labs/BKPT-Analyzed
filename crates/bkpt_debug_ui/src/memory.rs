// SPDX-License-Identifier: GPL-3.0-or-later
use crate::{DebugWorkspace, PanelInstance, PanelKind, workspace::button};
use bkpt_debug_model::{self as m, InspectionContext, InspectionData, PanelId, PanelStatus};
use bkpt_debug_runtime::{
    Command, DebugActor, HaltContext, Symbol, SymbolContext, ValueAction, ValueOutcome,
    ValueRequest,
};
use gpui::{prelude::*, *};
use gpui_component::{
    Sizable,
    scroll::{Scrollbar, ScrollbarShow},
    input::{Input, InputEvent, InputState},
    tooltip::Tooltip,
};
use va_gpui_kit::theme::{MONO_FONT, Palette, sp};

const PAGE: u64 = 128;
const ROW_HEIGHT: f32 = 23.;
// Keep recently viewed neighbors at this halt so reversing direction need not
// read the target again. Never prefetch a page the user hasn't scrolled to.
const RETAIN_PAGES: u64 = 3;

struct Pin {
    parent: PanelId,
    read: PanelId,
    symbol: Symbol,
    catalog: SymbolContext,
    scroll: UniformListScrollHandle,
    visible_pages: std::ops::Range<u64>,
    pages: std::collections::BTreeMap<u64, PanelId>,
    requested: Option<HaltContext>,
}

impl Pin {
    fn matching_image<'a>(
        &self,
        connection: &'a m::Connection,
    ) -> Result<&'a m::CoreState, &'static str> {
        let core = connection
            .cores()
            .get(&self.catalog.role)
            .ok_or("Waiting for this core to attach")?;
        let image = m::config::ImageId(self.symbol.image_id.clone());
        let expected = self
            .catalog
            .identities
            .get(&image)
            .filter(|id| !id.is_empty())
            .ok_or("Cannot verify the pinned ELF. Select the symbol again.")?;
        let actual = core
            .artifacts
            .get(&image)
            .filter(|id| !id.is_empty())
            .ok_or("The pinned image is unavailable on this core.")?;
        if expected != actual {
            return Err("The attached ELF differs from the pinned ELF. Select the symbol again.");
        }
        Ok(core)
    }

    fn rebind(&mut self, connection: &m::Connection) {
        if !connection.synchronized() || self.catalog.current(Some(connection)) {
            return;
        }
        // Offline and attached catalogs carry the same per-image ELF identity.
        // Preserve the exact symbol (including duplicate names), never an old read.
        if let Ok(core) = self.matching_image(connection) {
            self.catalog.session = Some(connection.session_id().to_owned());
            self.catalog.source_revision = Some(core.source_revision);
            self.catalog.identities = core.artifacts.clone();
            self.requested = None;
        }
    }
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
    pub(super) fn reject_write(&mut self, ticket: u64, reason: &str) {
        if let Some(edit) = self
            .editor
            .as_mut()
            .filter(|edit| edit.ticket == Some(ticket))
        {
            edit.ticket = None;
            edit.error = Some(reason.to_owned());
        }
    }

    pub(super) fn writing(&self, parent: PanelId) -> bool {
        self.editor
            .as_ref()
            .is_some_and(|e| e.parent == parent && e.ticket.is_some())
    }

    pub(super) fn owns(&self, parent: PanelId, read: PanelId) -> bool {
        self.pins
            .iter()
            .any(|p| p.parent == parent && p.pages.values().any(|id| *id == read))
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
        self.pin_symbol(parent, catalog, symbol, cx);
    }

    pub(super) fn edit_symbol_here(
        &mut self,
        parent: PanelId,
        catalog: &SymbolContext,
        symbol: &Symbol,
        cx: &mut Context<Self>,
    ) {
        if self.live.memory.writing(parent)
            || symbol.size == 0
            || !catalog.current(self.live.snapshot.connection.as_ref())
            || self
                .live
                .inputs
                .get(&parent)
                .is_none_or(|i| i.selection.core_role != catalog.role)
        {
            return;
        }
        if let Some(existing) = self
            .live
            .memory
            .pins
            .iter()
            .find(|pin| pin.parent == parent)
        {
            self.remove_pin(existing.read, cx);
        }
        self.pin_symbol(parent, catalog, symbol, cx);
    }

    fn pin_symbol(
        &mut self,
        parent: PanelId,
        catalog: &SymbolContext,
        symbol: &Symbol,
        cx: &mut Context<Self>,
    ) {
        let image = m::config::ImageId(symbol.image_id.clone());
        if let Some(pin) = self.live.memory.pins.iter_mut().find(|p| {
            p.parent == parent
                && p.catalog.role == catalog.role
                && p.symbol.name == symbol.name
                && p.symbol.image_id == symbol.image_id
                && p.symbol.address == symbol.address
                && p.symbol.size == symbol.size
                && p.symbol.elf == symbol.elf
                && (p.catalog == *catalog || catalog.identities.get(&image).is_some_and(|id| {
                    !id.is_empty() && p.catalog.identities.get(&image) == Some(id)
                }))
        }) {
            pin.catalog = catalog.clone();
            pin.requested = None;
        } else {
            let read = self.presentations.inspector_id();
            self.live.memory.pins.push(Pin {
                parent,
                read,
                catalog: catalog.clone(),
                symbol: symbol.clone(),
                scroll: Default::default(),
                visible_pages: 0..1,
                pages: Default::default(),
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
            if let Some(connection) = connection.filter(|_| !self.recordings.active()) {
                pin.rebind(connection);
            }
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
            if current != pin.requested || current.is_none() {
                closed.extend(std::mem::take(&mut pin.pages).into_values());
                pin.requested = None;
            }
            if current.is_none() || self.live.snapshot.busy.is_some() {
                continue;
            }
            pin.requested = current;
            pin.pages.retain(|index, read| {
                if *index >= pin.visible_pages.start.saturating_sub(RETAIN_PAGES)
                    && *index < pin.visible_pages.end + RETAIN_PAGES
                {
                    true
                } else {
                    closed.push(*read);
                    false
                }
            });
            for index in pin.visible_pages.clone() {
                let Some((address, length)) =
                    page(pin.symbol.address, pin.symbol.size, index * PAGE)
                else {
                    continue;
                };
                if pin.pages.contains_key(&index) {
                    continue;
                }
                let read = if index == 0 {
                    pin.read
                } else {
                    self.presentations.inspector_id()
                };
                pin.pages.insert(index, read);
                let selection = m::Selection {
                    core_role: pin.catalog.role.clone(),
                    image_id: Some(pin.symbol.image_id.as_str().into()),
                    frame: 0,
                    saved_context: None,
                };
                commands.push((
                    read,
                    selection,
                    m::InspectionQuery::Memory {
                        address,
                        length,
                        allow_side_effects: allowed,
                    },
                ));
            }
        }
        for read in closed {
            if self
                .live
                .memory
                .editor
                .as_ref()
                .is_some_and(|e| e.read == read && e.ticket.is_none())
            {
                self.live.memory.editor = None;
            }
            self.close_variable_read(read, cx);
        }
        for (panel, selection, query) in commands {
            let generation = self.live.intents.begin(panel, selection.clone());
            self.command(
                Command::InspectAt {
                    panel,
                    selection,
                    query,
                    generation,
                },
                cx,
            );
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
            .is_some_and(|e| e.parent == parent && (discard || e.ticket.is_none()))
        {
            self.live.memory.editor = None;
        }
        let reads: Vec<_> = self
            .live
            .memory
            .pins
            .iter_mut()
            .filter(|p| p.parent == parent)
            .flat_map(|p| {
                p.requested = None;
                std::mem::take(&mut p.pages).into_values()
            })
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

    fn remove_pin(&mut self, read: PanelId, cx: &mut Context<Self>) {
        let Some(index) = self.live.memory.pins.iter().position(|p| p.read == read) else {
            return;
        };
        if self
            .live
            .memory
            .writing(self.live.memory.pins[index].parent)
        {
            return;
        }
        let pin = self.live.memory.pins.remove(index);
        for id in pin.pages.into_values() {
            if self
                .live
                .memory
                .editor
                .as_ref()
                .is_some_and(|e| e.read == id)
            {
                self.live.memory.editor = None;
            }
            self.close_variable_read(id, cx);
        }
        self.live.memory.feedback.remove(&pin.parent);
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
        let events =
            cx.subscribe_in(
                &input,
                window,
                |this, _, event: &InputEvent, _, cx| match event {
                    InputEvent::PressEnter { .. } => this.write_byte(cx),
                    InputEvent::Blur
                        if this
                            .live
                            .memory
                            .editor
                            .as_ref()
                            .is_some_and(|edit| edit.ticket.is_none()) =>
                    {
                        this.live.memory.editor = None;
                        cx.notify();
                    }
                    _ => {}
                },
            );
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

    fn toggle_memory_radix(&mut self, id: PanelId, cx: &mut Context<Self>) {
        let previous = self.bytes_per_row(id);
        if !self.live.memory.bits.remove(&id) {
            self.live.memory.bits.insert(id);
        }
        let width = self.bytes_per_row(id);
        for pin in self.live.memory.pins.iter().filter(|pin| pin.parent == id) {
            let offset = pin.scroll.0.borrow().base_handle.offset().y;
            let top = (-offset / sp(ROW_HEIGHT)).floor() as usize;
            pin.scroll
                .scroll_to_item_strict(top * previous / width, ScrollStrategy::Top);
        }
        if self
            .live
            .memory
            .editor
            .as_ref()
            .is_some_and(|e| e.parent == id && e.ticket.is_none())
        {
            self.live.memory.editor = None;
        }
        cx.notify();
    }

    pub(super) fn bytes_per_row(&self, parent: PanelId) -> usize {
        if self.live.memory.bits.contains(&parent) {
            4
        } else {
            16
        }
    }

    fn pin_rows(&self, pin: &Pin, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let parent = pin.parent;
        let key = pin.read;
        let width = self.bytes_per_row(parent) as u64;
        let count = pin.symbol.size.div_ceil(width) as usize;
        let palette = *p;
        let list = uniform_list(
            ("symbol-bytes", key.0),
            count,
            cx.processor(move |this, range: std::ops::Range<usize>, window, cx| {
                let Some(pin) = this.live.memory.pins.iter().find(|pin| pin.read == key) else {
                    return Vec::new();
                };
                let pages =
                    range.start as u64 * width / PAGE..(range.end as u64 * width).div_ceil(PAGE);
                // GPUI also measures row zero on every layout, even far down the list.
                let cancel = this.live.memory.editor.as_ref().is_some_and(|edit| {
                    edit.ticket.is_none()
                        && pin.pages.values().any(|id| *id == edit.read)
                        && !range.contains(
                            &((edit.address.saturating_sub(pin.symbol.address) as usize)
                                / width as usize),
                        )
                });
                if range != (0..1) && !range.is_empty() && (pages != pin.visible_pages || cancel) {
                    cx.defer_in(window, move |this, _, cx| {
                        if let Some(pin) =
                            this.live.memory.pins.iter_mut().find(|pin| pin.read == key)
                        {
                            pin.visible_pages = pages;
                            if cancel {
                                this.live.memory.editor = None;
                            }
                            this.sync_memory_pins(cx);
                            cx.notify();
                        }
                    });
                }
                let p = &palette;
                range
                    .map(|index| {
                        let offset = index as u64 * width;
                        let start = u64::from(pin.symbol.address) + offset;
                        let end = start + width.min(pin.symbol.size - offset);
                        let mut row = div()
                            .id(SharedString::from(format!("pin-{}-{index}", key.0)))
                            .flex()
                            .items_center()
                            .h(sp(ROW_HEIGHT))
                            .overflow_x_scroll()
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .font_family(MONO_FONT)
                                    .text_color(p.text_dim)
                                    .child(format!("+{offset:04X} ")),
                            );
                        let read = pin.pages.get(&(offset / PAGE)).copied();
                        match read
                            .and_then(|id| Some((id, this.live.snapshot.panels.get(&id)?.status())))
                        {
                            Some((
                                read,
                                PanelStatus::Ready {
                                    context,
                                    data: InspectionData::Memory(blocks),
                                },
                            )) => {
                                for block in blocks {
                                    let Some(base) =
                                        bkpt_debug_runtime::parse_address(&block.address)
                                    else {
                                        continue;
                                    };
                                    let first = start.max(base);
                                    let last = end.min(
                                        base.saturating_add((block.contents.len() / 2) as u64),
                                    );
                                    if first >= last {
                                        continue;
                                    }
                                    let bytes =
                                        2 * (first - base) as usize..2 * (last - base) as usize;
                                    if let Some(hex) = block.contents.get(bytes) {
                                        row = row.children(this.memory_cells(
                                            parent,
                                            read,
                                            context,
                                            first,
                                            hex,
                                            start..end,
                                            p,
                                            cx,
                                        ));
                                    }
                                }
                                row
                            }
                            Some((
                                _,
                                PanelStatus::Failed(reason) | PanelStatus::Unavailable(reason),
                            )) => row.text_color(p.danger).child(reason.clone()),
                            _ => row.text_color(p.text_dim).child("Reading…"),
                        }
                    })
                    .collect()
            }),
        )
        .track_scroll(&pin.scroll)
        .size_full();
        div()
            .id(("pin-viewport", key.0))
            .debug_selector(move || format!("memory-rows-{}", key.0))
            .relative()
            .h(sp(ROW_HEIGHT * count.min(7) as f32))
            .flex_shrink_0()
            .pr(Scrollbar::width())
            .child(list)
            .when(count > 7, |viewport| {
                viewport.child(
                    div().absolute().inset_0().child(
                        Scrollbar::vertical(&pin.scroll)
                            .id(("pin-scroll", key.0))
                            .scrollbar_show(ScrollbarShow::Always),
                    ),
                )
            })
            .into_any_element()
    }

    pub(super) fn has_memory_pin(&self, parent: PanelId) -> bool {
        self.live.memory.pins.iter().any(|pin| pin.parent == parent)
    }

    pub(super) fn memory_header(
        &self,
        panel: PanelInstance,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let id = panel.id;
        let bits = self.live.memory.bits.contains(&id);
        let input = self.live.inputs.get(&id);
        let allowed = input.is_some_and(|i| i.allow_side_effects);
        let edit = self.live.memory.editor.as_ref().filter(|e| e.parent == id);
        let hint = if self.recordings.active() {
            "Recorded memory"
        } else if !allowed {
            "Raw reads are off"
        } else if self
            .live
            .snapshot
            .connection
            .as_ref()
            .and_then(|c| input.and_then(|i| HaltContext::capture(c, &i.selection.core_role)))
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
        } else if let Some(edit) = edit {
            if edit.ticket.is_some() {
                "Writing…"
            } else if edit.bit.is_some() {
                "Enter writes the containing byte · Esc cancels"
            } else {
                "Enter writes · Esc cancels"
            }
        } else {
            "Double-click to edit"
        };
        let mut top = div()
            .flex()
            .flex_col()
            .min_h_0()
            .gap(sp(3.))
            .p(sp(6.))
            .child(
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
                            this.toggle_memory_radix(id, cx);
                        })),
                    )
                    .child(div().text_color(p.text_dim).child(hint)),
            );
        if !self.recordings.active() {
            top = top
                .child(
                    crate::workspace::checkbox(
                        ("memory-side-effects", id.0),
                        "Allow raw reads and write verification",
                        allowed,
                        p,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(input) = this.live.inputs.get_mut(&id) {
                            input.allow_side_effects = !input.allow_side_effects;
                        }
                        if this
                            .live
                            .memory
                            .editor
                            .as_ref()
                            .is_some_and(|e| e.parent == id && e.ticket.is_none())
                        {
                            this.live.memory.editor = None;
                        }
                        this.sync_memory_pins(cx);
                        cx.notify();
                    })),
                )
                .child(
                    div()
                        .text_color(p.text_dim)
                        .child("Peripheral reads can clear flags or consume data."),
                );
        }
        let mut pins = div()
            .id(("pinned-memory", id.0))
            .max_h(sp(228.))
            .min_h_0()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(sp(3.));
        for pin in self.live.memory.pins.iter().filter(|pin| pin.parent == id) {
            let read = pin.read;
            let title = div()
                .flex()
                .items_center()
                .gap(sp(5.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(pin.symbol.name.clone()),
                )
                .child(div().text_color(p.text_dim).child(format!(
                    "{} · 0x{:08X} · {} B",
                    pin.symbol.image_id, pin.symbol.address, pin.symbol.size
                )))
                .child(
                    button(("unpin", read.0), "×", p)
                        .tooltip(|window, cx| Tooltip::new("Remove this symbol").build(window, cx))
                        .on_click(cx.listener(move |this, _, _, cx| this.remove_pin(read, cx))),
                );
            let connection = self.live.snapshot.connection.as_ref();
            let mut card = div()
                .flex()
                .flex_col()
                .flex_shrink_0()
                .px(sp(4.))
                .bg(p.surface)
                .child(title);
            if page(pin.symbol.address, pin.symbol.size, 0).is_none() {
                card = card.child("No addressable storage");
            } else if connection.is_none() {
                card = card.child("Waiting for attachment");
            } else if !pin.catalog.current(connection) {
                let message = if self.recordings.active() {
                    "This pin belongs to another session."
                } else {
                    connection.and_then(|c| pin.matching_image(c).err())
                        .unwrap_or("Waiting for the current session")
                };
                card = card.child(message);
            } else if pin
                .requested
                .as_ref()
                .is_some_and(|halt| halt.current(connection))
            {
                card = card.child(self.pin_rows(pin, p, cx));
            } else if allowed || self.recordings.active() {
                card = card.child("Waiting for a halted target");
            }
            pins = pins.child(card);
        }
        top = top.child(pins);
        if let Some(error) = edit.and_then(|e| e.error.as_ref()) {
            top = top.child(div().text_color(p.danger).child(error.clone()));
        } else if let Some(message) = self
            .live
            .memory
            .feedback
            .get(&id)
            .filter(|_| edit.is_none())
        {
            top = top.child(div().text_color(p.text_dim).child(message.clone()));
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
                if let Some(editor) = self.live.memory.editor.as_ref().filter(|e| {
                    e.read == read && e.address == address && e.bit == bit && &e.context == context
                }) {
                    group = group.child(
                        div()
                            .id(("inline-byte", read.0))
                            .debug_selector(move || format!("memory-editor-{}", read.0))
                            .flex_shrink_0()
                            .w(sp(if bits { 18. } else { 28. }))
                            .h(sp(21.))
                            .bg(p.accent_soft)
                            .border_b_1()
                            .border_color(p.accent)
                            // Single-line Input propagates Enter after emitting PressEnter.
                            .on_action(|_: &gpui_component::input::Enter, _, cx| {
                                cx.stop_propagation()
                            })
                            .on_action(cx.listener(
                                |this, _: &gpui_component::input::Escape, _, cx| {
                                    if this
                                        .live
                                        .memory
                                        .editor
                                        .as_ref()
                                        .is_some_and(|e| e.ticket.is_none())
                                    {
                                        this.live.memory.editor = None;
                                        cx.notify();
                                    }
                                    cx.stop_propagation();
                                },
                            ))
                            .child(
                                Input::new(&editor.input)
                                    .xsmall()
                                    .appearance(false)
                                    .disabled(editor.ticket.is_some())
                                    .p_0()
                                    .size_full(),
                            ),
                    );
                    continue;
                }
                group = group.child(
                    div()
                        .id(SharedString::from(format!(
                            "mem-{}-{address}-{index}",
                            read.0
                        )))
                        .debug_selector(move || format!("memory-cell-{}-{address}-{index}", read.0))
                        .child(value)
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
    fn memory_pin_before_attach_follows_only_the_same_image(cx: &mut TestAppContext) {
        use bkpt_debug_model::{DebugSession, RunState};
        cx.update(gpui_component::init);
        let ws = cx.new(|_| DebugWorkspace::new());
        let window = cx.add_window(|_, _| Host);
        cx.update_window(window.into(), |_, window, cx| {
            ws.update(cx, |ws, cx| {
                let setup = bkpt_debug_runtime::config::Setup::draft(std::env::temp_dir());
                let mut session = DebugSession::new(setup.session.clone()).unwrap();
                ws.live.setup = Some(setup);
                let role = "application".into();
                let mut offline = ws.catalog_context(&role);
                offline.identities.insert("app".into(), "build".into());
                let symbol = bkpt_debug_runtime::Symbol {
                    name: "stack".into(),
                    address: 0x20000020,
                    size: 512,
                    image_id: "app".into(),
                    elf: "app.elf".into(),
                    function: false,
                    r#type: "object".into(),
                    section: Some("bss".into()),
                };
                ws.pin_memory_symbol(&offline, &symbol, window, cx);
                let pin = &ws.live.memory.pins[0];
                let (parent, read) = (pin.parent, pin.read);
                assert!(pin.pages.is_empty());
                assert!(ws.live.inputs[&parent].allow_side_effects);
                ws.live.inputs.get_mut(&parent).unwrap().allow_side_effects = false;
                let attached = crate::agent_activity::tests::snapshot();
                let mut core = attached.connection.as_ref().unwrap().cores()[&role].clone();
                ws.live.snapshot = attached;
                ws.sync_memory_pins(cx);
                let current = ws.catalog_context(&role);
                assert_eq!(ws.live.memory.pins[0].catalog, current);
                assert!(ws.live.memory.pins[0].pages.is_empty());
                ws.live.inputs.get_mut(&parent).unwrap().allow_side_effects = true;
                ws.sync_memory_pins(cx);
                assert!(ws.live.memory.owns(parent, read));
                ws.pin_memory_symbol(&current, &symbol, window, cx);
                assert_eq!(ws.live.memory.pins.len(), 1);
                ws.live.snapshot.connection = None;
                ws.sync_memory_pins(cx);
                assert!(ws.live.memory.pins[0].pages.is_empty());

                ws.pin_memory_symbol(&offline, &symbol, window, cx);
                assert_eq!(ws.live.memory.pins.len(), 1);
                assert_eq!(ws.live.memory.pins[0].read, read);

                core.state = RunState::Running;
                core.source_revision += 1;
                session
                    .connect("next".into(), 0, vec![core.clone()])
                    .unwrap();
                ws.live.snapshot.connection = session.connection().cloned();
                ws.sync_memory_pins(cx);
                assert!(ws.live.memory.pins[0].pages.is_empty());
                core.state = RunState::Halted;
                core.stop_id += 1;
                core.state_revision += 1;
                session
                    .connect("next".into(), 0, vec![core.clone()])
                    .unwrap();
                ws.live.snapshot.connection = session.connection().cloned();
                ws.sync_memory_pins(cx);
                let pin = &ws.live.memory.pins[0];
                assert_eq!(pin.requested.as_ref().unwrap().session, "next");
                assert_eq!(pin.pages[&0], read);

                core.artifacts.insert("app".into(), "rebuilt".into());
                session.connect("changed".into(), 0, vec![core]).unwrap();
                ws.live.snapshot.connection = session.connection().cloned();
                ws.sync_memory_pins(cx);
                let pin = &ws.live.memory.pins[0];
                assert!(pin.pages.is_empty());
                assert!(pin.requested.is_none());
                assert!(!pin.catalog.current(ws.live.snapshot.connection.as_ref()));
            })
        })
        .unwrap();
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
                assert!(ws.live.inputs[&parent].allow_side_effects);
                ws.live.inputs.get_mut(&parent).unwrap().allow_side_effects = false;
                ws.sync_memory_pins(cx);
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
            use gpui::{ParentElement, Styled};
            let palette = va_gpui_kit::theme::current_palette(cx);
            gpui::div().size_full().child(self.0.update(cx, |ws, cx| {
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
            assert!(ws.live.inputs[&parent].allow_side_effects);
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
            cx.update_window(window.into(), |_, w, cx| {
                w.refresh();
                w.draw(cx).clear(cx);
                let editor = w
                    .debug_element_bounds(&format!("memory-editor-{}", read.0))
                    .unwrap();
                assert!(
                    editor.contains(&pos),
                    "editor should replace the clicked cell"
                );
            })
            .unwrap();
            if bit.is_none() {
                cx.simulate_keystrokes(window.into(), "enter");
                ws.read_with(cx, |ws, _| {
                    let edit = ws.live.memory.editor.as_ref().unwrap();
                    assert!(edit.ticket.is_none());
                    assert_eq!(edit.error.as_deref(), Some("Debug workspace is not ready"));
                });
            }
            cx.simulate_keystrokes(window.into(), "escape");
            ws.read_with(cx, |ws, _| assert!(ws.live.memory.editor.is_none()));
        }
    }

    #[gpui::test]
    fn memory_rows_follow_symbol_scroll_and_preserve_address_in_bits(cx: &mut TestAppContext) {
        use gpui::ScrollStrategy;
        cx.update(gpui_component::init);
        let ws = cx.new(|_| DebugWorkspace::new());
        let setup_window = cx.add_window(|_, _| Host);
        let parent = cx
            .update_window(setup_window.into(), |_, window, cx| {
                ws.update(cx, |ws, cx| {
                    ws.live.setup = Some(bkpt_debug_runtime::config::Setup::draft(
                        std::env::temp_dir(),
                    ));
                    ws.live.snapshot = crate::agent_activity::tests::snapshot();
                    ws.reveal_panel(PanelKind::Symbols, cx);
                    ws.inputs(window, cx);
                    let parent = ws.presentations.views[&PanelKind::Symbols].slots[0].1.id;
                    assert!(ws.live.inputs[&parent].allow_side_effects);
                    ws.live.inputs.get_mut(&parent).unwrap().allow_side_effects = false;
                    let context = ws.catalog_context(&"application".into());
                    let symbol = bkpt_debug_runtime::Symbol {
                        name: "stack".into(),
                        size: 512,
                        address: 0x20000000,
                        r#type: "object".into(),
                        image_id: "app".into(),
                        elf: "app.elf".into(),
                        function: false,
                        section: Some("bss".into()),
                    };
                    ws.live.snapshot.symbols.insert(
                        parent,
                        bkpt_debug_runtime::SymbolCatalog {
                            context: context.clone(),
                            symbols: vec![symbol].into(),
                            filter: String::new(),
                            image: None,
                            generation: 1,
                            loading: false,
                            truncated: false,
                            error: None,
                        },
                    );
                    parent
                })
            })
            .unwrap();
        let (window, scroll) = {
            let content = cx.new(|_| PanelFixture(ws.clone(), PanelKind::Symbols));
            let window = cx.add_window(move |w, cx| gpui_component::Root::new(content, w, cx));
            let pos = cx
                .update_window(window.into(), |_, window, cx| {
                    window.refresh();
                    window.draw(cx).clear(cx);
                    window
                        .debug_element_bounds(&format!("symbol-edit-{}-0", parent.0))
                        .unwrap()
                        .center()
                })
                .unwrap();
            gpui::VisualTestContext::from_window(window.into(), cx)
                .simulate_click(pos, Default::default());
            let scroll = ws.update(cx, |ws, cx| {
                assert_eq!(ws.live.memory.pins[0].parent, parent);
                assert!(ws.live.memory.pins[0].pages.is_empty());
                ws.live.inputs.get_mut(&parent).unwrap().allow_side_effects = true;
                ws.sync_memory_pins(cx);
                let pin = &ws.live.memory.pins[0];
                assert_eq!(pin.pages.len(), 1);
                pin.scroll.clone()
            });
            (window, scroll)
        };
        let draw = |cx: &mut TestAppContext| {
            cx.update_window(window.into(), |_, window, cx| {
                window.refresh();
                window.draw(cx).clear(cx);
            })
            .unwrap();
            cx.run_until_parked();
        };
        draw(cx);
        scroll.scroll_to_item_strict(16, ScrollStrategy::Top);
        draw(cx);
        let read = ws.update(cx, |ws, cx| {
            assert_eq!(ws.live.memory.pins[0].visible_pages, 2..3);
            let read = ws.live.memory.pins[0].pages[&2];
            ws.toggle_memory_radix(parent, cx);
            read
        });
        draw(cx);
        ws.update(cx, |ws, cx| {
            let pin = &ws.live.memory.pins[0];
            assert_eq!(pin.visible_pages, 2..3);
            assert_eq!(pin.pages[&2], read);
            assert_eq!(pin.pages.len(), 2);
            ws.live.inputs.get_mut(&parent).unwrap().allow_side_effects = false;
            ws.sync_memory_pins(cx);
            assert!(ws.live.memory.pins[0].pages.is_empty());
        });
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
