// SPDX-License-Identifier: GPL-3.0-or-later

use crate::{CodeMode, DebugWorkspace, PanelInstance};
use bkpt_debug_model::{InspectionContext, InspectionData, Instruction, PanelStatus, RunState};
use editor::Editor;
use gpui::{prelude::*, *};
use gpui_component::{
    Disableable, Sizable,
    button::{Button, ButtonVariants},
    tooltip::Tooltip,
};
use std::{cell::RefCell, collections::BTreeSet, ops::Range, rc::Rc, time::Instant};
use util::ResultExt;
use va_gpui_kit::theme::{MONO_FONT, current_palette, sp};

#[derive(Clone, Debug)]
struct FunctionBand {
    name: SharedString,
    rust_name: Option<SharedString>,
    instructions: Range<usize>,
    rows: Range<usize>,
    source: Option<(String, Range<u32>)>,
}

impl FunctionBand {
    fn exact_lines(&self) -> bool {
        self.rust_name.is_some() || self.source.as_ref().is_some_and(|(file, _)| file.ends_with(".rs"))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SourceMapping {
    band: usize,
    assembly: Range<usize>,
    source: Range<u32>,
    exact_line: bool,
}

fn rust_function_name(raw: &str) -> Option<SharedString> {
    // Rust v0 has an unambiguous prefix. Legacy Rust and C++ share Itanium mangling.
    raw.starts_with("_R").then(|| rustc_demangle::try_demangle(raw).ok())
        .flatten().map(|function| format!("{function:#}").into())
}

fn rust_target_text(instruction: &str) -> Option<String> {
    // GDB annotates literal addresses as `0x... <symbol[+offset]>`.
    let (prefix, annotation) = instruction.strip_suffix('>')?.rsplit_once(" <")?;
    let address = prefix.split_whitespace().next_back()?.strip_prefix("0x")?;
    if address.is_empty() || !address.bytes().all(|byte| byte.is_ascii_hexdigit()) { return None; }
    let symbol = match annotation.split_once('+') {
        Some((symbol, offset)) => {
            let valid = if let Some(hex) = offset.strip_prefix("0x") {
                !hex.is_empty() && hex.bytes().all(|byte| byte.is_ascii_hexdigit())
            } else { !offset.is_empty() && offset.bytes().all(|byte| byte.is_ascii_digit()) };
            if !valid { return None; }
            symbol
        }
        None => annotation,
    };
    let name = rust_function_name(symbol)?;
    let suffix = &annotation[symbol.len()..];
    Some(format!("{prefix} <{name}{suffix}>"))
}

#[derive(Clone, Copy)]
enum Row {
    Start(usize),
    Instruction(usize),
    End(usize),
}

fn group_instructions(instructions: &[Instruction]) -> (Vec<FunctionBand>, Vec<Row>) {
    let mut bands = Vec::<FunctionBand>::new();
    let mut rows = Vec::new();
    for (index, instruction) in instructions.iter().enumerate() {
        let name = instruction
            .function
            .as_deref()
            .unwrap_or("Unknown function");
        let new_band = bands.last().is_none_or(|band| band.name.as_ref() != name)
            || instruction.function_offset == Some(0);
        if new_band {
            let count = bands.len();
            if let Some(last) = bands.last_mut() {
                rows.push(Row::End(count - 1));
                last.rows.end = rows.len();
            }
            let band_index = bands.len();
            bands.push(FunctionBand {
                name: name.to_owned().into(),
                rust_name: rust_function_name(name),
                instructions: index..index + 1,
                rows: rows.len()..rows.len(),
                source: None,
            });
            rows.push(Row::Start(band_index));
        }
        if let Some(band) = bands.last_mut() {
            band.instructions.end = index + 1;
            if let Some(source) = &instruction.source {
                if source.line > 0 {
                    match &mut band.source {
                        Some((path, range)) if path == &source.path => {
                            range.start = range.start.min(source.line - 1);
                            range.end = range.end.max(source.line);
                        }
                        None => {
                            band.source = Some((source.path.clone(), source.line - 1..source.line))
                        }
                        _ => {} // An inline header is outside the enclosing function document.
                    }
                }
            }
        }
        rows.push(Row::Instruction(index));
    }
    let count = bands.len();
    if let Some(last) = bands.last_mut() {
        rows.push(Row::End(count - 1));
        last.rows.end = rows.len();
    }
    (bands, rows)
}

/// A single physical Rust function can switch files and revisit the same
/// line. Keep machine order, including gaps without a line-table entry.
fn exact_source_runs<'a>(band: &FunctionBand, instructions: &'a [Instruction], mut visit: impl FnMut(Range<usize>, &'a bkpt_debug_model::SourceLocation)) {
    let rows = &instructions[band.instructions.clone()];
    let mut first = 0;
    while first < rows.len() {
        let location = rows[first].source.as_ref();
        let length = 1 + rows[first + 1..].iter().take_while(|row| row.source.as_ref() == location).count();
        if let Some(source) = location.filter(|source| source.line > 0) {
            let start = band.rows.start + 1 + first; // skip the physical function header
            visit(start..start + length, source);
        }
        first += length;
    }
}

#[derive(Default)]
struct ElasticBands {
    positions: Vec<[f32; 4]>,
    last_frame: Option<Instant>,
    first_mapping: usize,
}

impl ElasticBands {
    fn advance(&mut self, targets: &[[f32; 4]], now: Instant) -> bool {
        let elapsed = self
            .last_frame
            .map_or(1., |last| now.duration_since(last).as_secs_f32());
        self.last_frame = Some(now);
        if self.positions.len() != targets.len() {
            self.positions = targets.to_vec();
            return false;
        }
        // Time-based easing converges at the same speed on 60 Hz and 144 Hz displays.
        let amount = 1. - (-elapsed.min(0.1) * 24.).exp();
        let mut moving = false;
        for (position, target) in self.positions.iter_mut().zip(targets) {
            // Zero denotes an unmapped/offscreen row, not a position in the editor.
            if *position == [0.; 4] || *target == [0.; 4] {
                *position = *target;
                continue;
            }
            for (value, goal) in position.iter_mut().zip(target) {
                if (*value - goal).abs() < 0.25 {
                    *value = *goal;
                } else {
                    *value += (goal - *value) * amount;
                    moving = true;
                }
            }
        }
        moving
    }
}

pub(crate) struct DisassemblyView {
    dirty: bool,
    owner: WeakEntity<DebugWorkspace>,
    panel: PanelInstance,
    context: Option<InspectionContext>,
    instructions: Vec<Instruction>,
    bands: Vec<FunctionBand>,
    rows: Vec<Row>,
    scroll: UniformListScrollHandle,
    elastic: Rc<RefCell<ElasticBands>>,
    editor: Option<Entity<Editor>>,
    source_subscription: Option<Subscription>,
    message: String,
    current: bool,
    mixed: bool,
    animate: bool,
    breakpoints: BTreeSet<u64>,
    step_enabled: bool,
    perf: crate::perf::Profiler,
    source_ranges: Rc<Vec<SourceMapping>>,
    only_exact: bool,
    source_map_key: Option<(EntityId, usize, Option<std::rc::Rc<crate::native_source::LineMap>>)>,
    _observe: Subscription,
}

impl DebugWorkspace {
    pub(crate) fn disassembly_view(
        &self,
        panel: PanelInstance,
        cx: &mut Context<Self>,
    ) -> Entity<DisassemblyView> {
        if let Some(view) = self.code_sources.disassembly.borrow().get(&panel.id) {
            return view.clone();
        }
        let owner = cx.entity();
        let view = cx.new(|cx| DisassemblyView {
            dirty: true,
            owner: owner.downgrade(),
            panel,
            context: None,
            instructions: Vec::new(),
            bands: Vec::new(),
            rows: Vec::new(),
            scroll: UniformListScrollHandle::new(),
            elastic: Default::default(),
            editor: None,
            source_subscription: None,
            message: String::new(),
            current: false,
            mixed: true,
            animate: true,
            breakpoints: BTreeSet::new(),
            step_enabled: false,
            perf: self.perf.clone(),
            source_ranges: Rc::default(),
            only_exact: false,
            source_map_key: None,
            _observe: cx.observe(&owner, |this: &mut DisassemblyView, _, cx| {
                this.dirty = true;
                cx.notify();
            }),
        });
        self.code_sources
            .disassembly
            .borrow_mut()
            .insert(panel.id, view.clone());
        view
    }
}

impl DisassemblyView {
    #[cfg(feature = "automation")]
    pub(crate) fn diagnostics(&self) -> serde_json::Value {
        serde_json::json!({"panel":self.panel.id.0,"instructions":self.instructions.len(),"rows":self.rows.len(),
            "functions":self.bands.len(),"mappedFunctions":self.source_ranges.iter().map(|mapping| mapping.band).collect::<BTreeSet<_>>().len(),
            "functionHeaders":self.bands.iter().map(|band| serde_json::json!({
                "raw":band.name.as_ref(),"display":band.rust_name.as_ref().unwrap_or(&band.name).as_ref(),
                "firstInstruction":band.instructions.start,"endInstruction":band.instructions.end
            })).collect::<Vec<_>>(),
            "sourceMappings":self.source_ranges.iter().map(|mapping| serde_json::json!({
                "firstRow":mapping.assembly.start,"endRow":mapping.assembly.end,
                "firstSourceLine":mapping.source.start+1,"lastSourceLine":mapping.source.end,"exact":mapping.exact_line
            })).collect::<Vec<_>>(),
            "current":self.current,"message":self.message,"hasSourceEditor":self.editor.is_some(),"offset":f32::from(self.scroll.0.borrow().base_handle.offset().y),
            "bands":self.elastic.borrow().positions,"frameIndex":self.instructions.iter().position(|instruction|instruction.frame_address),
            "frameAddress":self.instructions.iter().find(|instruction|instruction.frame_address).map(|instruction|&instruction.address)})
    }
    fn sync(&mut self, cx: &mut Context<Self>) {
        let owner = self.owner.clone();
        owner.update(cx, |workspace, workspace_cx| {
            self.mixed = workspace.code_mode == CodeMode::Mixed;
            let status = workspace.live.snapshot.panels.get(&self.panel.id).map(|panel| panel.status());
            match status {
                Some(PanelStatus::Ready { context, data: InspectionData::Disassembly(instructions) }) => {
                    let changed = self.context.as_ref() != Some(context) || self.instructions != *instructions;
                    if changed {
                        let follow_frame = self.context.as_ref().is_none_or(|previous|
                            previous.session_id != context.session_id || previous.incarnation != context.incarnation
                                || previous.stop_id != context.stop_id || previous.selection != context.selection);
                        self.source_map_key = None;
                        self.context = Some(context.clone());
                        self.instructions.clone_from(instructions);
                        let (bands, rows) = group_instructions(instructions);
                        self.elastic.borrow_mut().positions.clear();
                        self.bands = bands;
                        self.rows = rows;
                        if follow_frame {
                            let selected = self.rows.iter().position(|row| matches!(row, Row::Instruction(index) if self.instructions[*index].frame_address)).unwrap_or(0);
                            self.scroll.scroll_to_item(selected, ScrollStrategy::Center);
                        }
                    }
                    self.current = workspace.live.snapshot.connection.as_ref().is_some_and(|connection| {
                        connection.synchronized() && connection.session_id() == context.session_id
                            && connection.incarnation() == context.incarnation
                            && connection.cores().get(&context.selection.core_role).is_some_and(|core|
                                core.state == RunState::Halted && core.stop_id == context.stop_id && core.state_revision == context.state_revision
                                    && core.source_revision == context.source_revision && core.artifacts == context.artifacts)
                    }) && workspace.live.snapshot.busy.is_none() && !workspace.live.snapshot.needs_refresh;
                    self.message = if self.current { format!("Frame #{} · halt {} · {} instructions", context.selection.frame, context.stop_id, instructions.len()) }
                        else { "Last halt · instruction actions unavailable while running".into() };
                    self.breakpoints = workspace.live.snapshot.source_breakpoints.get(&context.selection.core_role)
                        .into_iter().flat_map(|points| &points.points)
                        .filter(|point| breakpoint_image(workspace, context, point).as_deref() == selected_image(context))
                        .filter_map(|point| point.address.as_deref().and_then(address)).collect();
                    self.step_enabled = self.current && context.selection.frame == 0 && workspace.live.snapshot.controls.cores.get(&context.selection.core_role)
                        .is_some_and(|controls| controls.step_instruction.enabled);
                }
                other => {
                    let same_selection = self.context.as_ref().is_some_and(|context|
                        workspace.live.snapshot.connection.as_ref().is_some_and(|connection|
                            connection.session_id() == context.session_id && connection.incarnation() == context.incarnation)
                        && workspace.live.inputs.get(&self.panel.id).is_some_and(|input| input.selection == context.selection));
                    if !same_selection {
                        self.source_map_key = None;
                        self.context = None;
                        self.instructions.clear(); self.bands.clear(); self.rows.clear();
                    }
                    self.current = false;
                    self.step_enabled = false;
                    self.breakpoints.clear();
                    self.message = match other {
                        Some(PanelStatus::Pending) => "Reading instructions…".into(),
                        Some(PanelStatus::Failed(reason) | PanelStatus::Unavailable(reason)) => reason.clone(),
                        _ => "Connect and halt a core to inspect its instructions.".into(),
                    };
                }
            }
            let editor = if workspace.source.is_some() && workspace.presentations.views.get(&crate::PanelKind::Source)
                .is_none_or(|view| view.mode == crate::CorePresentation::Selected) {
                workspace.code_sources.active_editor.as_ref().and_then(WeakEntity::upgrade)
            } else {
                self.context.as_ref().and_then(|context| workspace.code_sources.inputs.get(&context.selection.core_role))
                    .map(|input| input.read(workspace_cx).editor.clone())
            };
            let buffer = editor.as_ref().and_then(|editor| editor.read(workspace_cx).buffer().read(workspace_cx).as_singleton());
            let path = buffer.as_ref().and_then(|buffer| buffer.read(workspace_cx).file().and_then(|file| file.as_local()).map(|file| file.abs_path(workspace_cx)));
            let lines = path.as_ref().and_then(|path| workspace.code_sources.documents.get(path))
                .map(|document| document.read(workspace_cx).lines(workspace_cx));
            let snapshot = buffer.as_ref().map(|buffer| buffer.read(workspace_cx).snapshot());
            let key = buffer.as_ref().zip(snapshot.as_ref()).map(|(buffer, snapshot)| (buffer.entity_id(), snapshot.syntax_update_count(), lines.clone()));
            if key != self.source_map_key || key.is_none() {
                if self.source_map_key != key { self.elastic.borrow_mut().positions.clear(); }
                self.source_map_key = key;
                let outlines = snapshot.as_ref().filter(|_| self.bands.iter().any(|band| !band.exact_lines())).map(|snapshot| snapshot.outline_items_as_points_containing(0..snapshot.len(), false, None)).unwrap_or_default();
                let mut mappings = Vec::new();
                if let (Some(path), Some(lines), Some(snapshot)) = (&path, &lines, &snapshot) {
                    let mut matched_paths = std::collections::HashMap::new();
                    let mut matches_editor = |file: &str| {
                        if let Some(matched) = matched_paths.get(file) { return *matched; }
                        let matched = workspace.source_matches(file, path);
                        matched_paths.insert(file.to_owned(), matched);
                        matched
                    };
                    for (index, band) in self.bands.iter().enumerate() {
                        if band.exact_lines() {
                            exact_source_runs(band, &self.instructions, |assembly, source| {
                                if matches_editor(&source.path) {
                                    let line = lines.shown_row(source.line - 1);
                                    mappings.push(SourceMapping { band: index, assembly, source: line..line + 1, exact_line: true });
                                }
                            });
                            continue;
                        }
                        let Some((source, range)) = &band.source else { continue; };
                        if !matches_editor(source) { continue; }
                        let start = lines.shown_row(range.start);
                        let range = start..lines.shown_row(range.end.saturating_sub(1)).max(start) + 1;
                        let named = named_source_range(&band.name, &range, &outlines);
                        let expanded = named.or_else(|| snapshot.outline_ranges_containing(
                            text::Point::new(range.start, 0)..text::Point::new(range.end.saturating_sub(1), 0))
                            .filter(|outline| outline.start.row <= range.start && outline.end.row >= range.end.saturating_sub(1))
                            .min_by_key(|outline| outline.end.row - outline.start.row))
                            .map(|outline| outline.start.row..outline.end.row + 1);
                        mappings.push(SourceMapping { band: index, assembly: band.rows.clone(), source: expanded.unwrap_or(range), exact_line: false });
                    }
                }
                if self.source_ranges.as_slice() != mappings {
                    self.elastic.borrow_mut().positions.clear();
                    self.only_exact = mappings.iter().all(|mapping| mapping.exact_line);
                    self.source_ranges = Rc::new(mappings);
                }
            }
            editor
        }).map(|editor| {
            if self.editor != editor {
                self.source_subscription = editor.as_ref().map(|editor| cx.observe(editor, |this, _, cx| { this.dirty = true; cx.notify(); }));
                self.editor = editor;
                self.elastic.borrow_mut().positions.clear();
            }
        }).log_err();
    }

    fn instruction_action(&self, index: usize, breakpoint: bool, cx: &mut Context<Self>) {
        let Some(context) = self.context.clone() else {
            return;
        };
        let Some(instruction) = self.instructions.get(index).cloned() else {
            return;
        };
        self.owner.update(cx, |workspace, cx| {
            let still_current = workspace.live.snapshot.panels.get(&self.panel.id).is_some_and(|panel|
                matches!(panel.status(), PanelStatus::Ready { context: current, .. } if *current == context));
            let current = workspace.live.snapshot.connection.as_ref().is_some_and(|connection|
                connection.synchronized() && connection.session_id() == context.session_id && connection.incarnation() == context.incarnation
                && connection.cores().get(&context.selection.core_role).is_some_and(|core|
                    core.state == RunState::Halted && core.stop_id == context.stop_id && core.state_revision == context.state_revision
                    && core.source_revision == context.source_revision && core.artifacts == context.artifacts));
            if !still_current || !current || workspace.live.snapshot.busy.is_some() || workspace.live.snapshot.needs_refresh { return; }
            if breakpoint {
                let Some(image) = selected_image(&context).map(str::to_owned) else {
                    workspace.show_debug_error("Select an image in Code before setting an instruction breakpoint.".into(), cx); return;
                };
                let Some(instruction_address) = address(&instruction.address) else { return; };
                let points = workspace.live.snapshot.source_breakpoints.get(&context.selection.core_role);
                let point = points.and_then(|points| points.points.iter().find(|point|
                    point.address.as_deref().and_then(address) == Some(instruction_address)
                        && breakpoint_image(workspace, &context, point).as_deref() == Some(&image)));
                if point.is_none() && points.is_some_and(|points| points.points.iter().any(|point|
                    point.address.as_deref().and_then(address) == Some(instruction_address)
                        && breakpoint_image(workspace, &context, point).is_none())) {
                    workspace.show_debug_error("An instruction breakpoint already exists here, but its image is unknown. Manage it in Breakpoints.".into(), cx);
                    return;
                }
                let command = if let Some(point) = point {
                    bkpt_debug_runtime::Command::RemoveBreakpoint { role: context.selection.core_role.clone(), number: point.number.clone() }
                } else {
                    bkpt_debug_runtime::Command::AddBreakpoint { role: context.selection.core_role.clone(), image: Some(image), location: format!("*{}", instruction.address) }
                };
                workspace.command(command, cx);
            } else if let Some(source) = instruction.source.filter(|source| source.line > 0) {
                workspace.navigate_source(context.selection.core_role, source, context.selection.frame, cx);
            }
        }).log_err();
    }
}

impl Render for DisassemblyView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.dirty {
            self.dirty = false;
            self.sync(cx);
        }
        let palette = current_palette(cx);
        let row_height = sp(22.);
        let list = uniform_list("disassembly-instructions", self.rows.len(), cx.processor(move |this, range: Range<usize>, _, cx| {
            let _timing = this.perf.scope(crate::perf::Scope::DisassemblyRows);
            range.filter_map(|index| {
                let row = *this.rows.get(index)?;
                let mut element = div().id(("assembly-row", index)).h(row_height).flex().items_center().gap(sp(8.)).px(sp(8.)).overflow_hidden();
                match row {
                    Row::Start(band) | Row::End(band) => {
                        let band = this.bands.get(band)?;
                        let start = matches!(row, Row::Start(_));
                        let complete = if start { this.instructions[band.instructions.start].function_offset == Some(0) }
                            else { this.instructions.get(band.instructions.end).is_some_and(|instruction| instruction.function_offset == Some(0)) };
                        element = element.bg(palette.surface).text_color(palette.accent)
                            .child(format!("{} {} · {}{}", if start { "┌" } else { "└" }, band.rust_name.as_ref().unwrap_or(&band.name),
                                if complete { "" } else { "range " }, if start { "start" } else { "end" }));
                        if band.rust_name.is_some() {
                            let raw = band.name.clone();
                            element = element.tooltip(move |window, cx| Tooltip::new(raw.clone()).build(window, cx));
                        }
                        if start && !(this.mixed && band.exact_lines()) {
                            if let Some((path, range)) = &band.source {
                                let source = bkpt_debug_model::SourceLocation { path: path.clone(), line: range.start + 1 };
                                let detail = format!("{}:{}", source.path, source.line);
                                element = element.child(div().id(("assembly-source", index)).min_w_0().text_ellipsis().text_color(palette.text_dim)
                                    .child(bkpt_debug_model::source_label(&source))
                                    .tooltip(move |window, cx| Tooltip::new(detail.clone()).build(window, cx)));
                            }
                        }
                    }
                    Row::Instruction(instruction_index) => {
                        let instruction = this.instructions.get(instruction_index)?;
                        let has_breakpoint = address(&instruction.address).is_some_and(|address| this.breakpoints.contains(&address));
                        element = element.when(instruction.frame_address, |row| row.bg(palette.info_soft))
                            .child(Button::new(("instruction-breakpoint", instruction_index)).debug_selector(move || format!("instruction-breakpoint-{instruction_index}")).ghost().xsmall().label(if has_breakpoint { "●" } else { "○" }).disabled(!this.current)
                                .tooltip("Toggle instruction breakpoint in the selected core and image")
                                .on_click(cx.listener(move |this, _, _, cx| { cx.stop_propagation(); this.instruction_action(instruction_index, true, cx); })))
                            .child(div().w(sp(12.)).flex_shrink_0().text_color(palette.accent).child(if instruction.frame_address { "▶" } else { "" }))
                            .child(div().w(sp(96.)).flex_shrink_0().text_color(palette.text_dim).child(instruction.address.clone()))
                            .child(div().w(sp(85.)).flex_shrink_0().text_color(palette.text_faint).child(instruction.opcodes.clone()))
                            .child(if let Some(text) = rust_target_text(&instruction.text) {
                                let raw = instruction.text.clone();
                                div().id(("instruction-target", index)).child(text).tooltip(move |window, cx| Tooltip::new(raw.clone()).build(window, cx)).into_any_element()
                            } else { instruction.text.clone().into_any_element() })
                            .when(this.mixed, |element| {
                                let previous = index.checked_sub(1).and_then(|index| match this.rows[index] {
                                    Row::Instruction(previous) => this.instructions[previous].source.as_ref(),
                                    _ => None,
                                });
                                let Some(source) = instruction.source.as_ref().filter(|location| location.line > 0 && (instruction.frame_address || Some(*location) != previous)) else { return element; };
                                let detail = format!("{}:{}", source.path, source.line);
                                element.child(div().id(("instruction-source", index)).text_ellipsis().text_color(palette.text_dim)
                                    .child(bkpt_debug_model::source_label(source))
                                    .tooltip(move |window, cx| Tooltip::new(detail.clone()).build(window, cx)))
                            })
                            .cursor_pointer().on_click(cx.listener(move |this, _, _, cx| this.instruction_action(instruction_index, false, cx)));
                    }
                }
                Some(element)
            }).collect::<Vec<_>>()
        })).debug_selector(|| "disassembly-instructions".into()).track_scroll(&self.scroll).h_full().flex_1().min_w_0();
        let ranges = self.source_ranges.clone();
        let only_exact = self.only_exact;
        let editor = self.editor.clone();
        let scroll = self.scroll.clone();
        let elastic = self.elastic.clone();
        let animate = self.animate;
        let view = cx.entity().downgrade();
        let perf = self.perf.clone();
        let canvas = canvas(
            move |bounds, window, cx| {
                let assembly_offset = f32::from(scroll.0.borrow().base_handle.offset().y);
                let y = |row: usize| row as f32 * f32::from(row_height) + assembly_offset;
                let height = f32::from(bounds.size.height);
                let visible = if only_exact {
                    let first = ranges.partition_point(|mapping| y(mapping.assembly.end) < 0.);
                    first..ranges.partition_point(|mapping| y(mapping.assembly.start) <= height)
                } else { 0..ranges.len() };
                let ranges = &ranges[visible.clone()];
                let source = editor
                    .as_ref()
                    .map(|editor| {
                        editor.update(cx, |editor, cx| {
                            let origin = editor
                                .last_bounds()
                                .map(|bounds| bounds.origin.y)
                                .unwrap_or(bounds.origin.y);
                            let snapshot = editor.snapshot(window, cx);
                            let height = editor
                                .style(cx)
                                .text
                                .line_height_in_pixels(window.rem_size());
                            let scroll = snapshot.scroll_position().y;
                            ranges
                                .iter()
                                .map(|mapping| {
                                    if mapping.exact_line && (y(mapping.assembly.end) < 0. || y(mapping.assembly.start) > f32::from(bounds.size.height)) { return None; }
                                    let range = &mapping.source;
                                    Some({
                                        let start =
                                            snapshot.display_snapshot.point_to_display_point(
                                                text::Point::new(range.start, 0).into(),
                                                text::Bias::Left,
                                            );
                                        let end = snapshot.display_snapshot.point_to_display_point(
                                            snapshot
                                                .display_snapshot
                                                .buffer_snapshot()
                                                .clip_point(
                                                    text::Point::new(
                                                        range.end.saturating_sub(1),
                                                        u32::MAX,
                                                    ),
                                                    text::Bias::Right,
                                                )
                                                .into(),
                                            text::Bias::Right,
                                        );
                                        [
                                            f32::from(origin - bounds.origin.y)
                                                + (f64::from(start.row().0) - scroll) as f32
                                                    * f32::from(height),
                                            f32::from(origin - bounds.origin.y)
                                                + (f64::from(end.row().0) + 1. - scroll) as f32
                                                    * f32::from(height),
                                        ]
                                    })
                                })
                                .collect::<Vec<_>>()
                        })
                    })
                    .unwrap_or_default();
                let offset = assembly_offset;
                let height = f32::from(bounds.size.height);
                let targets = ranges
                    .iter()
                    .enumerate()
                    .map(|(index, band)| {
                        let top = band.assembly.start as f32 * f32::from(row_height) + offset;
                        let bottom = band.assembly.end as f32 * f32::from(row_height) + offset;
                        let Some(left) = source.get(index).copied().flatten() else {
                            return [0.; 4];
                        };
                        [
                            left[0].clamp(0., height),
                            left[1].clamp(0., height),
                            top.clamp(0., height),
                            bottom.clamp(0., height),
                        ]
                    })
                    .collect::<Vec<_>>();
                if elastic.borrow().first_mapping != visible.start {
                    let mut state = elastic.borrow_mut();
                    state.first_mapping = visible.start;
                    state.positions.clear();
                }
                let moving = if animate {
                    elastic.borrow_mut().advance(&targets, Instant::now())
                } else {
                    elastic.borrow_mut().positions = targets;
                    false
                };
                if moving {
                    let view = view.clone();
                    window.on_next_frame(move |_, cx| {
                        view.update(cx, |_, cx| cx.notify()).log_err();
                    });
                }
                (visible.start, elastic.borrow().positions.clone())
            },
            move |bounds, (first, positions), window, _| {
                let _timing = perf.scope(crate::perf::Scope::DisassemblyBands);
                window.with_content_mask(Some(ContentMask { bounds }), |window| {
                    for (index, positions) in positions.iter().enumerate() {
                        let [left_top, left_bottom, right_top, right_bottom] = *positions;
                        if left_bottom - left_top < 0.5 && right_bottom - right_top < 0.5 {
                            continue;
                        }
                        let color =
                            [palette.accent, palette.info, palette.ok, palette.warn][(first + index) % 4];
                        let x1 = bounds.left() + sp(3.);
                        let x2 = bounds.right() - sp(3.);
                        let mid = (x1 + x2) / 2.;
                        let y = |value| bounds.top() + px(value);
                        let mut path = PathBuilder::fill();
                        path.move_to(point(x1, y(left_top)));
                        path.cubic_bezier_to(
                            point(x2, y(right_top)),
                            point(mid, y(left_top)),
                            point(mid, y(right_top)),
                        );
                        path.line_to(point(x2, y(right_bottom)));
                        path.cubic_bezier_to(
                            point(x1, y(left_bottom)),
                            point(mid, y(right_bottom)),
                            point(mid, y(left_bottom)),
                        );
                        path.close();
                        if let Some(path) = path.build().log_err() {
                            window.paint_path(path, color.opacity(0.16));
                        }
                        for (x, top, bottom) in
                            [(x1, left_top, left_bottom), (x2, right_top, right_bottom)]
                        {
                            window.paint_quad(fill(
                                Bounds::new(
                                    point(x, y(top)),
                                    size(sp(2.), px((bottom - top).max(1.))),
                                ),
                                color.opacity(0.65),
                            ));
                        }
                    }
                });
            },
        )
        .w(sp(88.))
        .h_full()
        .flex_shrink_0();
        div()
            .id("disassembly-view")
            .size_full()
            .flex()
            .flex_col()
            .min_w_0()
            .min_h_0()
            .bg(palette.editor_bg)
            .text_size(sp(11.))
            .text_color(palette.text)
            .font_family(MONO_FONT)
            .child(
                div()
                    .h(sp(28.))
                    .px(sp(8.))
                    .flex()
                    .items_center()
                    .gap(sp(8.))
                    .flex_shrink_0()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_ellipsis()
                            .child(self.message.clone()),
                    )
                    .child(
                        Button::new("assembly-step")
                            .debug_selector(|| "assembly-step".into())
                            .ghost()
                            .xsmall()
                            .label("Step instruction")
                            .disabled(!self.step_enabled)
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(context) = &this.context {
                                    let role = context.selection.core_role.clone();
                                    this.owner
                                        .update(cx, |workspace, cx| {
                                            let current = workspace.live.snapshot.panels.get(&this.panel.id).is_some_and(|panel|
                                                matches!(panel.status(), PanelStatus::Ready { context: current, .. } if current == context));
                                            if !current || context.selection.frame != 0 { return; }
                                            workspace.run_core(
                                                role,
                                                bkpt_debug_runtime::RunAction::StepInstruction,
                                                cx,
                                            )
                                        })
                                        .log_err();
                                }
                            })),
                    )
                    .child(
                        Button::new("assembly-animation")
                            .debug_selector(|| "assembly-animation".into())
                            .ghost()
                            .xsmall()
                            .label(if self.animate { "Elastic" } else { "Instant" })
                            .tooltip("Toggle elastic function-band animation")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.animate = !this.animate;
                                cx.notify();
                            })),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .overflow_hidden()
                    .when(self.mixed, |element| element.child(canvas))
                    .child(list),
            )
            .child(
                div()
                    .h(sp(22.))
                    .px(sp(8.))
                    .flex_shrink_0()
                    .text_color(palette.text_faint)
                    .child("Loaded range · function edges may continue beyond this snapshot"),
            )
    }
}

fn address(value: &str) -> Option<u64> {
    u64::from_str_radix(value.trim_start_matches("0x").trim_start_matches("0X"), 16).ok()
}

fn named_source_range(
    name: &str,
    source: &Range<u32>,
    outlines: &[language::OutlineItem<text::Point>],
) -> Option<Range<text::Point>> {
    let mut matches = outlines.iter().filter(|item| {
        item.range.start.row < source.end
            && item.range.end.row >= source.start
            && item.name_ranges.iter().any(|range| {
                item.text.get(range.clone()).is_some_and(|symbol| {
                    name == symbol
                        || name
                            .strip_suffix(symbol)
                            .is_some_and(|prefix| prefix.ends_with("::"))
                })
            })
    });
    match (matches.next(), matches.next()) {
        (Some(item), None) => Some(item.range.clone()),
        _ => None,
    }
}

fn selected_image(context: &InspectionContext) -> Option<&str> {
    context
        .selection
        .image_id
        .as_ref()
        .map(|image| image.0.as_str())
        .or_else(|| {
            if context.artifacts.len() == 1 {
                context
                    .artifacts
                    .keys()
                    .next()
                    .map(|image| image.0.as_str())
            } else {
                None
            }
        })
}

fn breakpoint_image(
    workspace: &DebugWorkspace,
    context: &InspectionContext,
    point: &bkpt_debug_model::Breakpoint,
) -> Option<String> {
    workspace
        .breakpoint_image(&context.selection.core_role, point)
        .or_else(|| {
            if context.artifacts.len() == 1 {
                context.artifacts.keys().next().map(|image| image.0.clone())
            } else {
                None
            }
        })
}

#[cfg(test)]
mod tests {
    use super::{ElasticBands, Instant, Instruction, group_instructions, named_source_range};
    fn instruction(function: &str, line: u32) -> Instruction {
        Instruction {
            address: "0x100000000".into(),
            function: Some(function.into()),
            function_offset: None,
            frame_address: false,
            opcodes: "00".into(),
            text: "nop".into(),
            source: Some(bkpt_debug_model::SourceLocation {
                path: "main.c".into(),
                line,
            }),
        }
    }
    #[test]
    fn groups_keep_noncontiguous_functions_and_optimized_lines_separate() {
        let (bands, rows) = group_instructions(&[
            instruction("a", 20),
            instruction("a", 12),
            instruction("b", 8),
            instruction("a", 30),
        ]);
        assert_eq!(bands.len(), 3);
        assert_eq!(rows.len(), 10);
        assert_eq!(
            bands[0].source.as_ref().map(|(_, range)| range.clone()),
            Some(11..20)
        );
        assert_eq!(bands[0].rows, 0..4);
        assert_eq!(bands[2].instructions, 3..4);
    }
    #[test]
    fn rust_source_runs_keep_the_pc_order_across_files_gaps_and_repeated_lines() {
        let symbol = "_RNvCsajxgknnkmbx_15stm32g4_embassy15inspect_reading";
        let row = |pc: &str, source: Option<(&str, u32)>| {
            let mut row = instruction(symbol, 1);
            row.address = pc.into();
            row.source = source.map(|(path, line)| bkpt_debug_model::SourceLocation { path: path.into(), line });
            row
        };
        let instructions = [
            row("0x08000358", Some(("src/main.rs", 57))),
            row("0x0800035c", Some(("src/main.rs", 57))),
            row("0x08000366", None),
            row("0x08000370", Some(("src/main.rs", 57))),
            row("0x080003d8", Some(("src/main.rs", 70))),
            row("0x080003da", Some(("core/hint.rs", 491))),
        ];
        let (bands, _) = group_instructions(&instructions);
        assert_eq!(bands.len(), 1);
        let band = &bands[0];
        assert_eq!(band.name.as_ref(), symbol);
        assert_eq!(band.rust_name.as_deref(), Some("stm32g4_embassy::inspect_reading"));
        assert!(band.exact_lines());
        let mut runs = Vec::new();
        super::exact_source_runs(band, &instructions, |range, source| runs.push((range, source.path.as_str(), source.line)));
        assert_eq!(runs, [(1..3, "src/main.rs", 57), (4..5, "src/main.rs", 57),
            (5..6, "src/main.rs", 70), (6..7, "core/hint.rs", 491)]);
        for ordinary in ["handler", "_ZN3foo3barEv", "_R_invalid"] {
            assert!(super::rust_function_name(ordinary).is_none());
        }
    }

    #[test]
    fn rust_branch_target_formatting_keeps_addresses_offsets_and_other_operands() {
        let raw = "bl\t0x80002b0 <_RNvCsajxgknnkmbx_15stm32g4_embassy14observe_values>";
        assert_eq!(super::rust_target_text(raw).as_deref(), Some("bl\t0x80002b0 <stm32g4_embassy::observe_values>"));
        assert_eq!(super::rust_target_text(&raw.replace('>', "+0x4>")).as_deref(), Some("bl\t0x80002b0 <stm32g4_embassy::observe_values+0x4>"));
        assert!(super::rust_target_text("bl 0x80002b0 <_ZN6Widget3runEv>").is_none());
        assert!(super::rust_target_text("cmp r0, r1").is_none());
    }

    #[test]
    fn zero_line_and_missing_prologues_keep_a_valid_legacy_header() {
        let mut unknown = instruction("handler", 0);
        unknown.source = None;
        let mut zero = instruction("handler", 0);
        zero.source.as_mut().unwrap().path = "inline.h".into();
        let (bands, _) = group_instructions(&[unknown, zero, instruction("handler", 9), instruction("handler", 5)]);
        assert_eq!(bands[0].source, Some(("main.c".into(), 4..9)));
        assert!(!bands[0].exact_lines());
        let mut demangled = instruction("app::handler", 9);
        demangled.source.as_mut().unwrap().path = "src/main.rs".into();
        assert!(group_instructions(&[demangled]).0[0].exact_lines());
    }

    #[test]
    fn unmapped_connectors_never_animate_through_other_source_rows() {
        let mut bands = ElasticBands::default();
        let now = Instant::now();
        let visible = [[35., 55., 100., 120.]];
        assert!(!bands.advance(&visible, now));
        assert!(!bands.advance(&[[0.; 4]], now + std::time::Duration::from_millis(16)));
        assert_eq!(bands.positions, [[0.; 4]]);
        assert!(!bands.advance(&visible, now + std::time::Duration::from_millis(32)));
        assert_eq!(bands.positions, visible);
    }

    #[test]
    fn elastic_bands_settle_and_do_not_schedule_idle_animation() {
        let mut bands = ElasticBands::default();
        let start = Instant::now();
        assert!(!bands.advance(&[[0., 20., 100., 200.]], start));
        for frame in 1..120 {
            bands.advance(
                &[[90., 120., 0., 30.]],
                start + std::time::Duration::from_millis(frame * 16),
            );
        }
        assert!(!bands.advance(
            &[[90., 120., 0., 30.]],
            start + std::time::Duration::from_secs(2)
        ));
        assert_eq!(bands.positions, vec![[90., 120., 0., 30.]]);
    }

    #[test]
    fn same_named_functions_and_inlined_files_do_not_merge() {
        let mut inlined = instruction("a", 900);
        inlined.source.as_mut().unwrap().path = "inline.h".into();
        let mut next = instruction("a", 25);
        next.function_offset = Some(0);
        let (bands, _) = group_instructions(&[instruction("a", 20), inlined, next]);
        assert_eq!(bands.len(), 2);
        assert_eq!(bands[0].source, Some(("main.c".into(), 19..20)));
        assert_eq!(bands[1].instructions, 2..3);
        assert!(!bands[0].exact_lines()); // preserve C function-outline connectors across headers
    }

    #[test]
    fn native_function_ranges_work_without_optional_body_captures() {
        let item = |start, end| language::OutlineItem {
            text: "handler".into(),
            name_ranges: vec![0..7],
            range: text::Point::new(start, 0)..text::Point::new(end, 1),
            ..Default::default()
        };
        let outlines = [item(1, 1), item(5, 10)];
        assert_eq!(
            named_source_range("handler", &(6..8), &outlines),
            Some(outlines[1].range.clone())
        );
        assert_eq!(
            named_source_range("module::handler", &(6..8), &outlines),
            Some(outlines[1].range.clone())
        );
        assert!(named_source_range("other_handler", &(6..8), &outlines).is_none());
        assert!(named_source_range("handler", &(6..8), &[item(5, 10), item(5, 10)]).is_none());
    }
}
