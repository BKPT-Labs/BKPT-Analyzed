// SPDX-License-Identifier: GPL-3.0-or-later
use crate::{workspace::button, DebugWorkspace, PanelInstance, PanelKind};
use bkpt_debug_model::{InspectionData, PanelStatus};
use bkpt_debug_runtime::Command;
use gpui::{prelude::*, *};
use gpui_component::{input::Input, tooltip::Tooltip};
use va_gpui_kit::theme::{sp, Palette, MONO_FONT};

pub(crate) mod registers;

impl PanelKind {
    /// One lane for each core. The instruction history draws its own and sends no inspections.
    pub(crate) fn has_core_lanes(self) -> bool {
        self.inspection() || self == Self::EtmHistory
    }
    pub(crate) fn inspection(self) -> bool {
        matches!(
            self,
            Self::Source
                | Self::Watch
                | Self::CallStack
                | Self::Registers
                | Self::Memory
                | Self::Breakpoints
                | Self::Symbols
                | Self::Peripherals
                | Self::FaultAnalyzer
        )
    }
}
impl DebugWorkspace {
    fn system_register_rows(
        &self, panel: PanelInstance, input: &crate::live::PaneInput,
        bank: &bkpt_debug_model::SystemRegisters, stop: u64, p: &Palette, cx: &mut Context<Self>,
    ) -> Div {
        let mut rows = div().flex().flex_col().flex_shrink_0().gap(sp(2.)).pr(sp(10.));
        let mut title = format!("{} · stop {stop}", bank.core);
        if let Some(word) = bank.registers.iter().find(|word| word.name == "DSCSR") {
            title.push_str(if word.value & (1 << 16) != 0 { " · Halted in Secure state" } else { " · Halted in Non-secure state" });
        }
        let profile = bank.profile.clone();
        rows = rows.child(div().id(("register-halt", panel.id.0)).text_size(sp(10.)).text_color(p.text_dim)
            .child(title).tooltip(move |window, cx| Tooltip::new(format!("Halt snapshot · {profile}")).build(window, cx)));
        let mut group = "";
        for word in &bank.registers {
            if group != word.group {
                group = &word.group;
                rows = rows.child(div().mt(sp(2.)).font_weight(FontWeight::SEMIBOLD).child(word.group.clone()));
            }
            let raw = format!("0x{:08X}", word.value);
            let name = word.name.clone();
            let previous = self.live.registers.get(&panel.id)
                .and_then(|pane| pane.core.changed.get(&name))
                .filter(|(address, _)| *address == word.address).map(|(_, value)| *value);
            let changed = previous.is_some();
            let expanded = input.expanded_register.as_ref() == Some(&name);
            let fields = crate::fault_registers::register(&name);
            let id = SharedString::from(format!("core-word-{}-{name}", panel.id.0));
            let expandable = fields.is_some() || changed;
            let label = fields.map_or(name.as_str(), |(label, _, _)| label);
            let mut detail = format!("{label} · 0x{:08X}", word.address);
            if name == "DFSR" {
                detail.push_str("\nStop handling may have cleared these flags. Fault Analyzer retains caught status.");
            }
            let row = div().id(id.clone()).debug_selector(move || id.to_string())
                .when(changed, |d| d.bg(p.warn_soft).text_color(p.warn).font_weight(FontWeight::SEMIBOLD))
                .flex().items_center().gap(sp(3.)).py(sp(1.)).font_family(MONO_FONT)
                .tooltip(move |window, cx| Tooltip::new(detail.clone()).build(window, cx))
                .child(div().w(sp(9.)).child(if !expandable { "" } else if expanded { "▾" } else { "›" }))
                .child(div().w(sp(58.)).flex_shrink_0().child(name.clone()))
                .child(div().flex_shrink_0().child(raw.clone()))
                .child(div().flex_1().min_w_0().truncate().text_right().text_color(p.text_dim)
                    .child(format!("0x{:08X}", word.address)))
                .when(expandable, |row| row.cursor_pointer()
                    .hover(|style| style.bg(p.surface_hover))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(input) = this.live.inputs.get_mut(&panel.id) {
                            input.expanded_register = (!expanded).then(|| name.clone());
                            cx.notify();
                        }
                    })));
            rows = rows.child(row);
            if expanded && expandable {
                rows = rows.child(crate::fault_analyzer::register_fields(
                    &input.selection.core_role, &word.name, &raw, &bank.profile, bank.security, bank.fpu, Some(previous.unwrap_or(word.value) ^ word.value), p,
                ));
            }
        }
        rows
    }

    pub(crate) fn breakpoint_row_label(&self, role: &bkpt_debug_model::config::CoreRole, point: &bkpt_debug_model::Breakpoint) -> String {
        if point.number.starts_with("watch:") {
            let mut label=format!("{} · {}", watchpoint_kind(point.kind.as_deref()), point.location);
            if self.live.setup.as_ref().is_some_and(|s|s.session.cores.len()>1) {label.push_str(&format!(" · {}",self.core_label(role)));}
            if self.live.setup.as_ref().and_then(|s|s.session.core(role)).is_some_and(|c|c.images.len()>1) {
                if let Some(image)=&point.image_id{label.push_str(&format!(" · {image}"));}
            }return label;
        }
        let core = self.live.setup.as_ref().and_then(|s| s.session.core(role));
        let core_label = self.live.setup.as_ref().filter(|s| s.session.cores.len() > 1).map(|_| self.core_label(role));
        let image = self.breakpoint_image(role, point);
        let image_label = core.filter(|c| c.images.len() > 1).map(|_| image.as_deref().unwrap_or("Image unknown"));
        breakpoint_label(point, core_label.as_deref(), image_label)
    }

    pub(crate) fn inspection(
        &self,
        panel: PanelInstance,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if panel.kind==PanelKind::Symbols {return self.symbols_view(panel,p,cx);}
        if panel.kind==PanelKind::Peripherals {return self.peripherals_view(panel,p,cx);}
        if panel.kind == PanelKind::FaultAnalyzer { return self.fault_analyzer(panel, p, cx); }
        let mut body = div()
            .id(("inspection", panel.id.0))
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .bg(p.well)
            .text_size(sp(11.5));
        let Some(input) = self.live.inputs.get(&panel.id) else {
            return body
                .p(sp(12.))
                .text_color(p.text_dim)
                .child("Configure a session in Setup to inspect this view.")
                .into_any_element();
        };
        if panel.kind == PanelKind::Registers && self.system_registers_available(input) {
            body = body.child(self.register_tabs(panel, input, p, cx));
            if let Some(pane) = self.live.registers.get(&panel.id) {
                if let Some(fraction) = pane.split {
                    return body.child(self.split_registers(panel, input, pane.secondary, fraction, p, cx)).into_any_element();
                }
            }
        }
        if panel.kind == PanelKind::Memory {
            body = body.child(self.memory_header(panel, p, cx));
        }
        if matches!(
            panel.kind,
            PanelKind::Memory | PanelKind::Watch
        ) {
            body = body
                .child(div().flex().items_center().gap(sp(6.)).p(sp(6.)).child(div().flex_1().min_w_0().child(Input::new(&input.text)))
                    .when(panel.kind==PanelKind::Memory,|d|d.child(button(("memory-read",panel.id.0),"Read",p).on_click(cx.listener(move|this,_,_,cx|this.refresh(panel,cx))))))
                .child(
                    div()
                        .px(sp(8.))
                        .text_color(p.text_dim)
                        .child(match panel.kind {
                            PanelKind::Memory => "Address browser · 128 bytes",
                            _ => "Expression · select an image for ambiguous symbols",
                        }),
                );
        }
        body.child(self.inspection_rows(panel, input, panel.id, p, cx)).into_any_element()
    }

    fn inspection_rows(&self, panel: PanelInstance, input: &crate::live::PaneInput, read: bkpt_debug_model::PanelId, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let mut rows = div()
            .id(("inspection-rows", read.0))
            .min_w_0()
            .when(panel.kind == PanelKind::Registers, |rows| rows.overflow_x_scroll())
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p(if panel.kind == PanelKind::Registers { sp(3.) } else { sp(8.) })
            .flex()
            .flex_col()
            .gap(sp(3.));
        if panel.kind == PanelKind::CallStack {
            rows = rows.child(self.rtos_strip(panel, p, cx));
        }
        if panel.kind == PanelKind::Watch {
            let watched = !self.symbol_watch_intents(&input.selection.core_role).is_empty();
            if watched || !self.recordings.active() {
                rows = rows.child(div().flex_shrink_0().text_color(p.text_dim)
                    .child(match (self.recordings.active(), watched) {
                        (true, _) => "Recorded watches",
                        (false, true) => "Live watches",
                        (false, false) => "Live watches · add one with + in Symbols or Monitor in Peripherals",
                    }))
                    .child(div().id(("watch-signals", panel.id.0)).max_h(sp(260.)).flex_shrink_0().overflow_y_scroll()
                        .child(self.live_symbol_rows(&input.selection.core_role, p, cx)));
            }
            rows = rows.children(self.rtos_card(panel.id, p, cx));
        }
        if panel.kind == PanelKind::CallStack && !matches!(
            self.live.snapshot.panels.get(&panel.id).map(|p| p.status()),
            Some(PanelStatus::Ready { data: InspectionData::Stack(frames), .. }) if !frames.is_empty()
        ) {
            rows = rows.child(self.stack_controls(panel.id, None, p, cx));
        }
        let saved = if panel.kind == PanelKind::Breakpoints {
            self.saved_point_rows(&input.selection.core_role)
        } else { vec![] };
        let snapshot = &self.live.snapshot;
        let waiting: Vec<_> = if panel.kind == PanelKind::Breakpoints {
            snapshot.waiting_breakpoints.iter().filter(|request| request.context.role == input.selection.core_role
                && request.context.matches(snapshot.connection.as_ref())).collect()
        } else { Vec::new() };
        let human_control = snapshot.control.driver == bkpt_debug_runtime::DebugActor::Human
            && snapshot.control.phase == bkpt_debug_runtime::HandoffPhase::Ready && !self.recordings.active();
        let can_send = human_control && snapshot.controls.cores.get(&input.selection.core_role)
            .is_some_and(|core| core.pending.is_none() && core.pause.enabled);
        let send_now = |request: &bkpt_debug_runtime::SourceBreakpointRequest, cx: &Context<Self>| {
            let request = request.clone();
            let id = format!("send-breakpoint-{}-{}", panel.id.0, request.ticket);
            button(SharedString::from(id.clone()), "Send now", p)
                .debug_selector(move || id.clone())
                .tooltip(|window, cx| Tooltip::new("Pause this core to apply its pending breakpoints").build(window, cx))
                .on_click(cx.listener(move |this, _, _, cx| this.command(
                    bkpt_debug_runtime::Command::SendWaitingBreakpoint(request.clone()), cx)))
        };
        for request in &waiting {
            if saved.iter().any(|row| request.saved_id.as_ref() == Some(&row.id) && request.context.image == row.target.image_id.0) { continue; }
            let label = format!("{} · pending {}", bkpt_debug_model::source_label(&request.source), match request.action {
                bkpt_debug_runtime::SourceBreakpointAction::Add { .. } => "breakpoint",
                bkpt_debug_runtime::SourceBreakpointAction::Remove { .. } => "removal",
            });
            rows = rows.child(div().flex().items_center().gap(sp(6.))
                .child(div().flex_1().min_w_0().text_ellipsis().overflow_hidden().child(label))
                .when(can_send, |row| row.child(send_now(request, cx)))
                .when(human_control && request.saved_id.is_none(), |row| {
                    let request = (*request).clone();
                    let id = format!("cancel-breakpoint-{}-{}", panel.id.0, request.ticket);
                    row.child(button(SharedString::from(id.clone()), "Cancel", p)
                        .debug_selector(move || id.clone())
                        .tooltip(|window, cx| Tooltip::new("Cancel this queued change").build(window, cx))
                        .on_click(cx.listener(move |this, _, _, cx| this.command(
                            bkpt_debug_runtime::Command::CancelWaitingBreakpoint(request.clone()), cx))))
                }));
        }
        for saved in &saved {
            let id = saved.id.clone();
            let target = saved.target.clone();
            let mut label = bound_source_label(&saved.requested, &saved.source);
            if self.live.setup.as_ref().is_some_and(|s| s.session.cores.len() > 1) {
                label.push_str(&format!(" · {}", self.core_label(&target.core_role)));
            }
            if self.live.setup.as_ref().and_then(|s| s.session.core(&target.core_role)).is_some_and(|c| c.images.len() > 1) {
                label.push_str(&format!(" · {}", target.image_id.0));
            }
            let detail = format!("{}:{}\n{}", saved.source.path, saved.source.line, saved.message);
            let glyph = saved.point.as_ref().map_or_else(
                || if saved.bind_failed() { "×" } else { "◇" },
                breakpoint_glyph,
            );
            // A failure that only lived in a tooltip read as a silent ×.
            let failure = (saved.point.is_none() && saved.bind_failed()).then(|| saved.message.clone());
            rows = rows.child(div().id(SharedString::from(format!("saved-breakpoint-{id}-{}", target.image_id.0)))
                .flex().items_center().gap(sp(6.)).h(sp(24.)).flex_shrink_0()
                .tooltip(move |window, cx| Tooltip::new(detail.clone()).build(window, cx))
                .child(div().w(sp(12.)).flex_shrink_0().text_color(p.danger).child(glyph))
                .child(div().flex_1().min_w_0().text_ellipsis().overflow_hidden().child(label))
                .when_some(waiting.iter().find(|request| can_send && request.saved_id.as_ref() == Some(&id)
                    && request.context.image == target.image_id.0), |row, request| row.child(send_now(request, cx)))
                .child(button(SharedString::from(format!("remove-saved-{}-{}", id, target.image_id.0)), "×", p)
                    .w(sp(22.)).flex_shrink_0()
                    .tooltip(|window, cx| Tooltip::new("Remove breakpoint").build(window, cx))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Err(reason) = this.remove_saved_breakpoint(&id, &target, cx) {
                            this.code_sources.marker_messages.insert(target.core_role.clone(), reason);
                        }
                        cx.notify();
                    }))));
            if let Some(point) = saved.point.as_ref().filter(|point| !point.locations.is_empty()) {
                rows = rows.child(breakpoint_location_rows(panel.id, point, p));
            }
            if let Some(failure) = failure {
                rows = rows.child(div().pl(sp(18.)).flex_shrink_0().truncate()
                    .text_size(sp(10.)).text_color(p.err).child(failure));
            }
        }
        let state = self.live.snapshot.panels.get(&read);
        let status = state.map(|s| s.status());
        rows = match status {
            _ if self.live.snapshot.waiting_inspections.contains(&read) =>
                rows.text_color(p.text_dim).child(if self.live.snapshot.busy.as_deref() == Some("Configuring instruction history") {
                    "Waiting for instruction capture…"
                } else { "Waiting for a read slot…" }),
            None if panel.kind == PanelKind::Breakpoints => rows.when(saved.is_empty(), |r| r.child("Breakpoint list has not been read.")),
            // This is about the expression. Without one it reads as if the live watches had no value.
            None if panel.kind == PanelKind::Watch && input.text.read(cx).value().trim().is_empty() => rows,
            None => rows
                .text_color(p.text_dim)
                .child("No snapshot. Read when this core is halted."),
            Some(PanelStatus::Pending) => rows.text_color(p.text_dim).child("Reading…"),
            Some(PanelStatus::Unavailable(reason) | PanelStatus::Failed(reason)) => {
                rows.text_color(p.text_dim).child(reason.clone())
            }
            Some(PanelStatus::Ready { context, data }) => {
                rows = rows.when(!matches!(panel.kind, PanelKind::Breakpoints | PanelKind::CallStack)
                    && !matches!(data, InspectionData::SystemRegisters(_)), |rows| rows.child(
                    div()
                        .text_size(sp(10.))
                        .text_color(p.text_faint)
                        .child(format!("Halt snapshot · stop {}", context.stop_id)),
                ));
                match data {
                    InspectionData::Globals(..) | InspectionData::ValueInfo(_) => {},
                    InspectionData::Variables(values) | InspectionData::Children(bkpt_debug_model::VariableChildren { variables: values, .. }) => {
                        if values.is_empty() {
                            rows = rows.child("No variables in this frame");
                        }
                        for (i, value) in values.iter().enumerate() {
                            let expansion = state.and_then(|s| s.expansion(i));
                            let row = div()
                                .id(SharedString::from(format!("var-{}-{i}", panel.id.0)))
                                .flex()
                                .gap(sp(8.))
                                .font_family(MONO_FONT)
                                .child(div().min_w(sp(100.)).text_color(p.text_dim).child(format!(
                                    "{}{}",
                                    if expansion.is_some() { "› " } else { "" },
                                    value.name
                                )))
                                .child(div().flex_1().child(value.value.clone()));
                            rows = rows.child(row.when_some(expansion, |row, expansion| {
                                row.cursor_pointer()
                                    .hover(|s| s.bg(p.surface_hover))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let Some(input) = this.live.inputs.get(&panel.id) else {
                                            return;
                                        };
                                        let generation = this
                                            .live
                                            .intents
                                            .begin(panel.id, input.selection.clone());
                                        this.live.snapshot.panels.remove(&panel.id);
                                        this.command(
                                            Command::ExpandAt {
                                                panel: panel.id,
                                                expansion: expansion.clone(),
                                                generation,
                                            },
                                            cx,
                                        )
                                    }))
                            }));
                        }
                    }
                    InspectionData::Stack(frames) => {
                        rows = rows.child(self.stack_cards(panel, context, frames, p, cx));
                    }
                    InspectionData::Disassembly(instructions) => {
                        if instructions.is_empty() {
                            rows = rows.child("No instructions returned for this frame");
                        }
                        for (index, instruction) in instructions.iter().enumerate() {
                            rows =
                                rows.child(
                                    div()
                                        .id(("instruction", index))
                                        .flex()
                                        .flex_col()
                                        .font_family(MONO_FONT)
                                        .when_some(instruction.source.clone(), |d, source| {
                                            let role = input.selection.core_role.clone();
                                            let frame = input.selection.frame;
                                            let detail = format!("{}:{}", source.path, source.line);
                                            d.child(
                                                button(
                                                    ("instruction-source", index),
                                                    bkpt_debug_model::source_label(&source),
                                                    p,
                                                )
                                                .text_color(p.text_dim)
                                                .tooltip(move |window, cx| Tooltip::new(detail.clone()).build(window, cx))
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.navigate_source(
                                                        role.clone(),
                                                        source.clone(),
                                                        frame,
                                                        cx,
                                                    )
                                                })),
                                            )
                                        })
                                        .child(
                                            div()
                                                .flex()
                                                .gap(sp(10.))
                                                .whitespace_nowrap()
                                                .child(
                                                    div()
                                                        .w(sp(92.))
                                                        .text_color(p.text_dim)
                                                        .child(instruction.address.clone()),
                                                )
                                                .child(
                                                    div()
                                                        .w(sp(80.))
                                                        .text_color(p.text_faint)
                                                        .child(instruction.opcodes.clone()),
                                                )
                                                .child(instruction.text.clone()),
                                        ),
                                );
                        }
                    }
                    InspectionData::SystemRegisters(bank) => {
                        // Keep the bank's scroll position off the short Pending view.
                        if let Some(pane) = self.live.registers.get(&panel.id) {
                            rows = rows.track_scroll(&pane.core_scroll);
                        }
                        rows = rows.child(self.system_register_rows(panel, input, bank, context.stop_id, p, cx));
                    }
                    InspectionData::Registers(values) => {
                        if let Some(pane) = self.live.registers.get(&panel.id) {
                            rows = rows.track_scroll(&pane.general_scroll);
                        }
                        for (index, value) in values.iter().enumerate() {
                            rows = rows.child(self.general_register_row(panel.id, index, value, p, cx));
                        }
                    }
                    InspectionData::Memory(blocks) => {
                        for block in blocks {
                            rows = rows.child(
                                div()
                                    .font_family(MONO_FONT)
                                    .text_color(p.text_dim)
                                    .child(format!("{}{}{}",block.address,
                                        block.symbol.as_ref().map_or(String::new(),|s|format!(" · {s}")),
                                        block.image_id.as_ref().filter(|_|self.live.setup.as_ref().and_then(|s|s.session.core(&input.selection.core_role)).is_some_and(|c|c.images.len()>1)).map_or(String::new(),|i|format!(" · {i}")))),
                            );
                            if let Some(start) = bkpt_debug_runtime::parse_address(&block.address) {
                                let width = self.bytes_per_row(panel.id);
                                for (index, line) in block.contents.as_bytes().chunks(width * 2).enumerate() {
                                    let offset = index * width;
                                    let Some(address) = start.checked_add(offset as u64) else { break; };
                                    if let Ok(hex) = std::str::from_utf8(line) {
                                        rows = rows.child(div().id(SharedString::from(format!("raw-{}-{address}",panel.id.0))).flex().overflow_x_scroll().flex_shrink_0().items_center()
                                            .child(div().font_family(MONO_FONT).text_color(p.text_dim).child(format!("+{offset:04X} ")))
                                            .children(self.memory_cells(panel.id, panel.id, context, address, hex, 0..u64::MAX, p, cx)));
                                    }
                                }
                            }
                        }
                    }
                    InspectionData::Breakpoints(points) => {
                        if points.is_empty() && saved.is_empty() {
                            rows = rows.child("No breakpoints on this core");
                        }
                        for point in points {
                            if saved.iter().any(|s| s.point.as_ref().is_some_and(|p| p.number == point.number)) { continue }
                            let number = point.number.clone();
                            let role = context.selection.core_role.clone();
                            let label = self.breakpoint_row_label(&role, point);
                            let mut detail = point.source.as_ref().map(|s| format!("{}:{}", s.path, s.line)).unwrap_or_else(|| point.location.clone());
                            if let Some(kind) = &point.kind { detail.push_str(&format!("\n{kind}")); }
                            detail.push_str(&format!("\n{:?}", point.status()));
                            if let Some(condition) = &point.condition { detail.push_str(&format!("\nCondition: {condition}")); }
                            if let Some(message) = &point.message { detail.push_str(&format!("\n{message}")); }
                            rows = rows.child(
                                div().id(SharedString::from(format!("breakpoint-row-{}-{number}", panel.id.0)))
                                    .flex().items_center().gap(sp(6.)).h(sp(24.)).flex_shrink_0()
                                    .tooltip(move |window, cx| Tooltip::new(detail.clone()).build(window, cx))
                                    .child(div().w(sp(12.)).flex_shrink_0().text_color(p.danger).child(breakpoint_glyph(point)))
                                    .child(div().flex_1().min_w_0().text_ellipsis().overflow_hidden().child(label))
                                    .child(
                                        button(
                                            SharedString::from(format!(
                                                "remove-breakpoint-{}-{number}",
                                                panel.id.0
                                            )),
                                            "×",
                                            p,
                                        )
                                        .w(sp(22.)).flex_shrink_0()
                                        .tooltip(|window, cx| Tooltip::new("Remove breakpoint").build(window, cx))
                                        .on_click(
                                            cx.listener(move |this, _, _, cx| {
                                                this.command(
                                                    Command::RemoveBreakpoint {
                                                        role: role.clone(),
                                                        number: number.clone(),
                                                    },
                                                    cx,
                                                )
                                            }),
                                        ),
                                    ),
                            );
                            if !point.locations.is_empty() { rows = rows.child(breakpoint_location_rows(panel.id, point, p)); }
                        }
                    }
                }
                rows
            }
        };
        rows.into_any_element()
    }
}

fn breakpoint_location_rows(panel: bkpt_debug_model::PanelId, point: &bkpt_debug_model::Breakpoint, p: &Palette) -> AnyElement {
    if point.locations.len() <= 6 {
        return div().children(point.locations.iter().map(|location| breakpoint_location_row(location, p))).into_any_element();
    }
    let locations = point.locations.clone();
    let palette = *p;
    uniform_list(SharedString::from(format!("breakpoint-locations-{}-{}", panel.0, point.number)), locations.len(),
        move |range, _, _| range.map(|index| breakpoint_location_row(&locations[index], &palette)).collect::<Vec<_>>())
        .h(sp(120.)).flex_shrink_0().into_any_element()
}

fn breakpoint_location_row(location: &bkpt_debug_model::BreakpointLocation, p: &Palette) -> Div {
    let mut parts = Vec::new();
    if let Some((_, index)) = location.number.as_deref().and_then(|number| number.rsplit_once('.')) {
        if index.parse::<u32>().is_ok() { parts.push(format!("Location {index}")); }
    }
    if let Some(source) = &location.source {
        parts.push(bkpt_debug_model::source_label(source));
    } else if let Some(function) = &location.function {
        parts.push(function.clone());
    }
    if location.resolved() {
        parts.extend(location.address.iter().cloned());
    } else {
        parts.push("Unresolved location".into());
    }
    if location.enabled == Some(false) { parts.push("Disabled".into()); }
    parts.extend(location.image_id.iter().cloned());
    div().pl(sp(24.)).h(sp(20.)).flex_shrink_0().text_size(sp(10.)).text_color(p.text_dim).child(parts.join(" · "))
}

fn breakpoint_glyph(point: &bkpt_debug_model::Breakpoint) -> &'static str {
    use bkpt_debug_model::BreakpointStatus;
    match point.status() {
        BreakpointStatus::Set | BreakpointStatus::Conditional => "●",
        BreakpointStatus::Disabled => "○",
        BreakpointStatus::Rejected => "×",
        _ => "◇",
    }
}

fn watchpoint_kind(kind: Option<&str>) -> &str {
    match kind {
        Some("hw watchpoint" | "watchpoint") => "Write",
        Some("read watchpoint") => "Read",
        Some("acc watchpoint") => "Read/write",
        Some(other) => other,
        None => "Data breakpoint",
    }
}

/// Display-only relation. Saved breakpoint edits still require exact source identity.
#[derive(Clone, Copy, PartialEq, Eq)]
enum BindingPath { Same, Ambiguous, Different }

fn binding_path(request: &str, bound: &str) -> BindingPath {
    use BindingPath::*;
    if crate::source_markers::same_source_path(std::path::Path::new(request), std::path::Path::new(bound)) {
        return Same;
    }
    // Recordings retain the path convention of the machine that built the ELF.
    let requested = request.replace('\\', "/");
    let actual = bound.replace('\\', "/");
    let absolute = |path: &str| path.starts_with('/') || path.as_bytes().get(1..3) == Some(b":/");
    let windows = actual.as_bytes().get(1..3) == Some(b":/") || actual.starts_with("//") || bound.contains('\\');
    let equal = |a: &str, b: &str| if windows { a.eq_ignore_ascii_case(b) } else { a == b };
    if equal(&requested, &actual) { return Same; }
    if absolute(&requested) || !absolute(&actual) { return Different; }
    let mut actual_parts = actual.rsplit('/');
    let mut matched = 0;
    for part in requested.rsplit('/').filter(|part| !part.is_empty() && *part != ".") {
        if part == ".." || !actual_parts.next().is_some_and(|value| equal(value, part)) { return Different; }
        matched += 1;
    }
    match matched { 0 => Different, 1 => Ambiguous, _ => Same }
}

pub(crate) fn binding_detail(requested: &bkpt_debug_model::SourceLocation, bound: &bkpt_debug_model::SourceLocation) -> Option<String> {
    (requested.line != bound.line || binding_path(&requested.path, &bound.path) != BindingPath::Same).then(||
        format!("Requested {}:{} · bound at {}:{}", requested.path, requested.line, bound.path, bound.line))
}

fn bound_source_label(requested: &bkpt_debug_model::SourceLocation, bound: &bkpt_debug_model::SourceLocation) -> String {
    let original = bkpt_debug_model::source_label(requested);
    match binding_path(&requested.path, &bound.path) {
        BindingPath::Same if requested.line == bound.line => original,
        BindingPath::Same => format!("{original} → {}", bound.line),
        BindingPath::Ambiguous => format!("{original} · bound at {}:{}", bound.path, bound.line),
        BindingPath::Different => {
            let actual = bkpt_debug_model::source_label(bound);
            if original == actual {
                format!("{}:{} → {}:{}", requested.path, requested.line, bound.path, bound.line)
            } else { format!("{original} → {actual}") }
        }
    }
}

/// Visible identity never includes the debugger's private handle.
fn breakpoint_label(point: &bkpt_debug_model::Breakpoint, core: Option<&str>, image: Option<&str>) -> String {
    let mut label = point.source.as_ref().map(bkpt_debug_model::source_label).unwrap_or_else(|| {
        point.location.rsplit(['/', '\\']).next().unwrap_or(&point.location).to_owned()
    });
    if let (Some(source), Some((path, line))) = (&point.source, point.location.rsplit_once(':')) {
        if let Ok(line) = line.parse::<u32>() {
            if point.verified && !path.is_empty() {
                let requested = bkpt_debug_model::SourceLocation { path: path.trim_matches('\'').to_owned(), line };
                label = bound_source_label(&requested, source);
            }
        }
    }
    for part in [core, image].into_iter().flatten() { label.push_str(" · "); label.push_str(part); }
    label
}
#[cfg(test)]
mod tests {
    use super::breakpoint_label;
    use crate::{DebugWorkspace, PanelKind};
    use gpui::{AppContext, Context, Entity, IntoElement, ParentElement, Render, Styled, TestAppContext, Window};

    struct RegistersPane(Entity<DebugWorkspace>);
    impl Render for RegistersPane {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let palette = va_gpui_kit::theme::current_palette(cx);
            gpui::div().size_full().child(self.0.update(cx, |ws, cx| {
                ws.inputs(window, cx);
                let panel = ws.presentations.views[&PanelKind::Registers].slots[0].1;
                ws.inspection(panel, &palette, cx)
            }))
        }
    }

    #[gpui::test]
    fn core_tab_expands_fault_fields_and_returns_to_general(cx: &mut TestAppContext) {
        use bkpt_debug_model as m;
        cx.update(gpui_component::init);
        let ws = cx.new(|_| DebugWorkspace::new());
        ws.update(cx, |ws, _| {
            ws.live.setup = Some(bkpt_debug_runtime::config::Setup::draft(std::env::temp_dir()));
            ws.layout.open(PanelKind::Registers.primary(), true);
        });
        let window = cx.add_window({
            let ws = ws.clone();
            move |_, _| RegistersPane(ws)
        });
        let point = |selector: &str, cx: &mut TestAppContext| {
            cx.update_window(window.into(), |_, w, cx| {
                w.refresh();
                w.draw(cx).clear(cx);
                w.debug_element_bounds(selector).unwrap().center()
            }).unwrap()
        };
        let panel = cx.update_window(window.into(), |_, w, cx| {
            w.draw(cx).clear(cx);
            ws.read(cx).presentations.views[&PanelKind::Registers].slots[0].1.id
        }).unwrap();
        let click = |selector: &str, cx: &mut TestAppContext| {
            let position = point(selector, cx);
            gpui::VisualTestContext::from_window(window.into(), cx).simulate_click(position, Default::default());
        };
        click(&format!("registers-{}-Core", panel.0), cx);
        ws.update(cx, |ws, _| {
            assert!(ws.live.inputs[&panel].core_registers);
            let selection = ws.live.inputs[&panel].selection.clone();
            let context = m::InspectionContext {
                incarnation: 1, session_id: "test".into(), endpoint: "cpu-a".into(), selection: selection.clone(),
                state_revision: 1, stop_id: 1, source_revision: 1, artifacts: Default::default(),
            };
            let data = m::InspectionData::SystemRegisters(m::SystemRegisters {
                core: "Cortex-M4".into(), profile: "armv7-m".into(), security: false, fpu: true,
                registers: vec![m::SystemRegister {
                    name: "CFSR".into(), group: "Fault status".into(), address: 0xe000ed28, value: 512,
                }],
            });
            ws.live.snapshot.panels.insert(panel, m::PanelState::observed(selection, m::PanelStatus::Ready { context, data }));
        });
        click(&format!("core-word-{}-CFSR", panel.0), cx);
        point("fault-field-application-CFSR-PRECISERR", cx);
        click(&format!("registers-{}-General", panel.0), cx);
        ws.update(cx, |ws, _| {
            assert!(!ws.live.inputs[&panel].core_registers);
            assert!(!ws.live.snapshot.panels.contains_key(&panel));
        });
    }

    #[test]
    fn relative_source_path_preserves_directories_and_host_style() {
        use super::{binding_path, BindingPath::*};
        assert!(binding_path("src/main.rs", r"D:\Projects\blink\src\main.rs") == Same);
        assert!(binding_path("SRC/main.rs", r"D:\Projects\blink\src\main.rs") == Same);
        assert!(binding_path("D:/PROJECTS/BLINK/SRC/main.rs", r"D:\Projects\blink\src\main.rs") == Same);
        assert!(binding_path("boot/main.rs", r"D:\Projects\blink\src\main.rs") == Different);
        assert!(binding_path("SRC/main.rs", "/build/blink/src/main.rs") == Different);
        assert!(binding_path("../src/main.rs", "/build/blink/src/main.rs") == Different);
        let mut request = bkpt_debug_model::SourceLocation { path: "src/main.rs".into(), line: 21 };
        let bound = bkpt_debug_model::SourceLocation { path: "/blink/src/main.rs".into(), line: 21 };
        assert!(super::binding_detail(&request, &bound).is_none());
        assert_eq!(super::bound_source_label(&request, &bound), "main.rs:21");
        request.path = "main.rs".into();
        assert_eq!(super::binding_detail(&request, &bound).as_deref(), Some("Requested main.rs:21 · bound at /blink/src/main.rs:21"));
        assert_eq!(super::bound_source_label(&request, &bound), "main.rs:21 · bound at /blink/src/main.rs:21");
    }
    #[test]
    fn binding_in_another_source_keeps_both_files_even_at_the_same_line() {
        let requested = bkpt_debug_model::SourceLocation { path: "firmware/main.rs".into(), line: 21 };
        let resolved = bkpt_debug_model::SourceLocation { path: "executor/poll.rs".into(), line: 21 };
        assert_eq!(super::bound_source_label(&requested, &resolved), "main.rs:21 → poll.rs:21");
    }
    #[test]
    fn breakpoint_rows_hide_handles_and_only_show_relevant_identity() {
        let p = bkpt_debug_model::Breakpoint { locations: Vec::new(), kind: None, number: "1123".into(), location: "C:\\build\\app.c:36".into(), source: Some(bkpt_debug_model::SourceLocation { path: "C:\\build\\app.c".into(), line: 36 }), address: Some("0x1234".into()), image_id: Some("app".into()), enabled: true, verified: true, pending: false, condition: None, message: None };
        assert_eq!(breakpoint_label(&p, None, None), "app.c:36");
        assert_eq!(breakpoint_label(&p, None, Some("app")), "app.c:36 · app");
        assert_eq!(breakpoint_label(&p, Some("M7"), Some("app")), "app.c:36 · M7 · app");
    }
    #[test]
    fn friendly_watchpoint_names_keep_access_type() {
        let workspace = crate::DebugWorkspace::new();
        for (kind, expected) in [("hw watchpoint", "Write"), ("read watchpoint", "Read"), ("acc watchpoint", "Read/write"), ("backend-specific", "backend-specific")] {
            let point = bkpt_debug_model::Breakpoint { locations: Vec::new(),
                kind: Some(kind.into()), number: "watch:5".into(), location: "GPIOA.ODR".into(),
                address: None, source: None, image_id: None, enabled: true, verified: true,
                pending: false, condition: None, message: None,
            };
            assert_eq!(workspace.breakpoint_row_label(&"worker".into(), &point), format!("{expected} · GPIOA.ODR"));
        }
    }
}
