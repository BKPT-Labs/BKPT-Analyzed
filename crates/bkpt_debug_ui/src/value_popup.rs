// SPDX-License-Identifier: GPL-3.0-or-later
//! The variable under the pointer, read and changed in the editor while its core is halted.
use crate::{
    inline_watch::wait_for,
    native_source::SourceView,
    source_syntax::{compiled_name, declared_at, expression_at, function_at, is_c, is_rust, source_name},
    symbols::image_badge,
    workspace::button,
    DebugWorkspace,
};
use bkpt_debug_model::{
    config::{CoreRole, ImageId}, InspectionContext, InspectionData, InspectionQuery, PanelStatus, RunState, Selection, ValueInfo,
};
use bkpt_debug_runtime::{Command, ValueAction, ValueRequest};
use editor::{Editor, ExternalHover};
use gpui::{prelude::*, *};
use gpui_component::{input::{Input, InputEvent, InputState}, Sizable};
use std::{ops::Range, path::Path, time::Duration};
use text::{ToOffset as _, ToPoint as _};
use va_gpui_kit::theme::{current_palette, sp, MONO_FONT};

const READ_LIMIT: Duration = Duration::from_secs(3);
/// How far above the stack pointer an address still counts as the stack.
const STACK_REACH: u64 = 16 * 1024;

/// What has to be known about an expression before the debugger may read it unasked.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Check {
    /// A variable by itself: it is in the memory of the program or in a register of the core.
    Nothing,
    /// Where it is. A macro can stand for a register of a peripheral, and a pointer or a
    /// reference can lead to one.
    Address,
    /// That the name is not a variable of the function that the frame is in.
    Variable,
    /// The user decides.
    Ask,
}

#[derive(Clone, Debug)]
struct ValueQuery {
    label: String,
    expression: String,
    root: String,
    range: Range<text::Anchor>,
    selection: Selection,
    declared: bool,
    through_pointer: bool,
    check: Check,
}

impl DebugWorkspace {
    pub(crate) fn hover_value(
        &mut self,
        path: &Path,
        view: &Entity<SourceView>,
        position: text::Anchor,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<Option<ExternalHover>> {
        let Some(query) = self.value_query(path, view, position, cx) else { return Task::ready(None) };
        let editor = view.read(cx).editor.downgrade();
        cx.spawn_in(window, async move |workspace, cx| {
            let shown = first_answer(&workspace, &query, cx).await?;
            let workspace = workspace.upgrade()?;
            cx.update(|window, cx| {
                let range = query.range.clone();
                let view = cx.new(|cx| ValuePopup::new(workspace, editor, query, shown, window, cx));
                ExternalHover { range, focus: view.read(cx).focus.clone(), view: view.into() }
            }).ok()
        })
    }

    fn value_query(&self, path: &Path, view: &Entity<SourceView>, position: text::Anchor, cx: &App) -> Option<ValueQuery> {
        if self.recordings.active() || self.live.snapshot.busy.is_some() { return None; }
        let role = self.source_role(view)?;
        let role = self.file_role(&role, path).clone();
        let connection = self.live.snapshot.connection.as_ref().filter(|connection| connection.synchronized())?;
        let core = connection.cores().get(&role).filter(|core| core.state == RunState::Halted)?;
        let image = self.source_image_at(&role, path)?;
        let buffer = view.read(cx).editor.read(cx).buffer().read(cx).as_singleton()?;
        let snapshot = buffer.read(cx).snapshot();
        let offset = position.to_offset(&snapshot);
        let found = expression_at(&snapshot, offset)?;
        let variable = declared_at(&snapshot, offset, &found.root);
        let declared = variable.is_some() || matches!(found.root.as_str(), "self" | "this");
        // GDB looks for a name from where the frame stands. An inner block there, or here, can
        // have another variable of this name.
        let same = |row: u32| {
            if row > snapshot.max_point().row { return false; }
            let start = text::Point::new(row, snapshot.indent_size_for_line(row).len).to_offset(&snapshot);
            declared_at(&snapshot, start, &found.root) == variable
        };
        let rows = function_at(&snapshot, offset)
            .map(|function| function.start.to_point(&snapshot).row..=function.end.to_point(&snapshot).row);
        let frame = rows.and_then(|rows| self.frame_in(&role, path, |row| rows.contains(&row) && same(row), cx));
        let mut selection = Selection { core_role: role.clone(), image_id: Some(ImageId(image.clone())), frame: 0, saved_context: None };
        // Toolkit does not implement the address of a name with a scope in front of it. The
        // variable by itself is in the program, but a member of a C++ reference may not be.
        let direct = !found.through_pointer && (is_c(&snapshot) || found.text == found.root);
        let by_scope = if direct { Check::Nothing } else { Check::Ask };
        let (expression, check) = if let Some((level, saved)) = frame {
            selection.frame = level;
            selection.saved_context = saved;
            // C++ hides a reference behind the name of a variable.
            let known = declared && !found.through_pointer && (is_c(&snapshot) || is_rust(&snapshot));
            let check = if known { Check::Nothing } else if found.text.starts_with("::") { by_scope } else { Check::Address };
            (found.text.clone(), check)
        } else if declared {
            // It has a value only while its block runs, and no selected frame is in it.
            return None;
        } else if is_rust(&snapshot) || core.artifacts.len() > 1 {
            // Rust has no way to name a file. Toolkit binds the names of C to their image, but no
            // others, so for those the frame has to be in this file.
            if !is_c(&snapshot) {
                (selection.frame, selection.saved_context) = self.frame_in(&role, path, same, cx)?;
            }
            (found.text.clone(), Check::Variable)
        } else {
            let files = &self.code_sources.index.as_ref()?.image(&role, &image)?.files;
            let file = compiled_name(files, path)?;
            (format!("'{file}'::{}", found.text.trim_start_matches("::")), by_scope)
        };
        Some(ValueQuery {
            label: found.text,
            expression,
            root: found.root,
            range: snapshot.anchor_after(found.range.start)..snapshot.anchor_before(found.range.end),
            selection,
            declared,
            through_pointer: found.through_pointer,
            check,
        })
    }

    /// The selected frame, or else the innermost one, if it stands on one of these rows.
    fn frame_in(&self, role: &CoreRole, path: &Path, on: impl Fn(u32) -> bool, cx: &App) -> Option<(u32, Option<String>)> {
        let lines = self.code_sources.documents.get(path)?.read(cx).lines(cx);
        let source = self.code_sources.state.cores.get(role)?;
        let here = |location: &bkpt_debug_model::SourceLocation| {
            self.source_matches(&location.path, path) && on(lines.shown_row(location.line.saturating_sub(1)))
        };
        let saved = self.pinned_saved_context(role);
        // Other navigation (a breakpoint, a fault) moves the cursor away from its frame.
        let selected = self.selected_stack_frame(role).zip(source.cursor.as_ref())
            .filter(|(selected, cursor)| selected.frame == cursor.frame && (cursor.frame > 0 || saved.is_some()));
        if let Some((_, cursor)) = selected.filter(|(_, cursor)| here(&cursor.source)) {
            return Some((cursor.frame, saved));
        }
        source.halt.as_ref().filter(|halt| here(halt)).map(|_| (0, None))
    }

    fn write_value(&mut self, context: InspectionContext, expression: String, value: String, cx: &mut Context<Self>) -> Result<u64, String> {
        if let Some(busy) = &self.live.snapshot.busy {
            return Err(format!("Wait for the current operation: {busy}"));
        }
        let runtime = self.live.runtime.as_ref().ok_or("The debug session has ended")?;
        let ticket = self.live.value_ticket + 1;
        runtime.send(Command::ValueAction(ValueRequest { ticket, context, expression, action: ValueAction::Write(value) }))?;
        self.live.value_ticket = ticket;
        cx.notify();
        Ok(ticket)
    }
}

async fn read_value(
    workspace: &WeakEntity<DebugWorkspace>,
    selection: &Selection,
    expression: String,
    cx: &mut AsyncApp,
) -> Result<(InspectionContext, ValueInfo), String> {
    let started = workspace.update(cx, |this, cx| {
        let snapshots = this.live.runtime.as_ref()?.snapshots();
        // One read at a time: the next one takes the place of one that nobody waits for.
        let panel = match this.live.hover_read {
            Some(panel) => panel,
            None => *this.live.hover_read.insert(this.presentations.inspector_id()),
        };
        let generation = this.live.intents.begin(panel, selection.clone());
        let query = InspectionQuery::ValueInfo(expression);
        this.command(Command::InspectAt { panel, selection: selection.clone(), query, generation }, cx);
        Some((panel, generation, snapshots))
    });
    let (panel, generation, mut snapshots) = started.map_err(|error| error.to_string())?.ok_or("No debug session")?;
    let answer = wait_for(&mut snapshots, READ_LIMIT, cx, |snapshot| {
        if snapshot.inspection_generations.get(&panel) != Some(&generation) { return None; }
        match snapshot.panels.get(&panel)?.status() {
            PanelStatus::Ready { context, data: InspectionData::ValueInfo(info) } => Some(Ok((context.clone(), info.clone()))),
            PanelStatus::Failed(error) | PanelStatus::Unavailable(error) => Some(Err(error.clone())),
            _ => None,
        }
    }).await;
    workspace.update(cx, |this, cx| this.close_variable_read(panel, cx)).map_err(|error| error.to_string())?;
    answer.unwrap_or_else(|| Err("The value did not arrive in time".into()))
}

enum Shown {
    /// The address, if it is known.
    Ask(Option<u64>),
    Reading,
    Value { context: InspectionContext, info: ValueInfo, input: Option<Entity<InputState>> },
}

/// None if there is nothing to show: most words in a file are no variable of this moment.
async fn first_answer(workspace: &WeakEntity<DebugWorkspace>, query: &ValueQuery, cx: &mut AsyncApp) -> Option<Shown> {
    if query.check == Check::Ask {
        return Some(Shown::Ask(None));
    }
    if query.check == Check::Variable {
        let (_, info) = read_value(workspace, &query.selection, format!("&({})", query.root), cx).await.ok()?;
        let name = query.root.rsplit("::").next()?;
        if symbol_of(info.value.as_deref()?).is_none_or(|symbol| symbol != name) { return None; }
    }
    if query.check == Check::Address || query.through_pointer {
        match read_value(workspace, &query.selection, format!("&({})", query.expression), cx).await {
            Ok((_, info)) => {
                let address = info.value.unwrap_or_default();
                // The type does not tell: a typedef and the register types of Rust hide `volatile`.
                if symbol_of(&address).is_none() {
                    let address = number_of(&address);
                    let stack = read_value(workspace, &query.selection, "$sp".into(), cx).await.ok()
                        .and_then(|(_, info)| number_of(&info.value?));
                    let on_stack = address.zip(stack)
                        .is_some_and(|(address, stack)| address.checked_sub(stack).is_some_and(|above| above < STACK_REACH));
                    if !on_stack { return Some(Shown::Ask(address)); }
                }
            }
            // A variable that is in a register of the core.
            Err(_) if query.declared && query.label == query.root => {}
            // A bit field has no address either. Anything else is no variable.
            Err(_) if query.declared => return Some(Shown::Ask(None)),
            Err(_) => return None,
        }
    }
    let (context, info) = read_value(workspace, &query.selection, query.expression.clone(), cx).await.ok()?;
    info.value.as_ref()?;
    Some(Shown::Value { context, info, input: None })
}

/// The variable that GDB names behind an address: `0x20000010 <counter+4>`.
fn symbol_of(address: &str) -> Option<String> {
    let name = address.split_once('<')?.1.split_once('>')?.0;
    let name = source_name(name.split('+').next()?).0;
    Some(name.rsplit("::").next()?.to_owned())
}

/// The number in front of a printed address: `0x20000010 <counter+4>`.
fn number_of(address: &str) -> Option<u64> {
    let digits = address.strip_prefix("0x")?;
    let end = digits.find(|c: char| !c.is_ascii_hexdigit()).unwrap_or(digits.len());
    u64::from_str_radix(&digits[..end], 16).ok()
}

/// The part of a printed value that can be written back.
fn editable_text(value: &str) -> Option<&str> {
    if value.is_empty() || value.starts_with(['{', '[', '<', '"']) { return None; }
    if let Some((number, _)) = value.split_once(" '") { return Some(number); }
    if value.starts_with("0x") { return value.split(' ').next(); }
    Some(value)
}

struct ValuePopup {
    workspace: WeakEntity<DebugWorkspace>,
    editor: WeakEntity<Editor>,
    query: ValueQuery,
    /// Named where the project has several.
    core: Option<String>,
    stop: Option<u64>,
    focus: FocusHandle,
    shown: Shown,
    error: Option<String>,
    ticket: Option<u64>,
    reading: Option<Task<()>>,
    input_events: Option<Subscription>,
    _follow: Subscription,
}

impl ValuePopup {
    fn new(
        workspace: Entity<DebugWorkspace>,
        editor: WeakEntity<Editor>,
        query: ValueQuery,
        shown: Shown,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let follow = cx.observe_in(&workspace, window, |this, workspace, window, cx| this.follow(&workspace, window, cx));
        let role = &query.selection.core_role;
        let (core, stop) = {
            let workspace = workspace.read(cx);
            let several = workspace.setup().is_some_and(|setup| setup.session.cores.len() > 1);
            (several.then(|| workspace.core_label(role)), stop_of(workspace, role))
        };
        let mut this = Self {
            workspace: workspace.downgrade(), editor, query, core, stop, focus: cx.focus_handle(), shown: Shown::Reading,
            error: None, ticket: None, reading: None, input_events: None, _follow: follow,
        };
        this.show(shown, window, cx);
        this
    }

    fn show(&mut self, mut shown: Shown, window: &mut Window, cx: &mut Context<Self>) {
        if let Shown::Value { context, info, input } = &mut shown {
            let text = info.value.as_deref().and_then(editable_text).filter(|_| context.selection.saved_context.is_none());
            *input = text.map(|text| cx.new(|cx| InputState::new(window, cx).default_value(text.to_owned())));
            self.input_events = input.as_ref().map(|input| cx.subscribe(input, |this, _, event, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) { this.submit(cx); }
            }));
        }
        self.shown = shown;
        cx.notify();
    }

    fn read_anyway(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.shown = Shown::Reading;
        self.error = None;
        let (workspace, query) = (self.workspace.clone(), self.query.clone());
        self.reading = Some(cx.spawn_in(window, async move |this, cx| {
            let answer = read_value(&workspace, &query.selection, query.expression, cx).await;
            let shown = this.update_in(cx, |this, window, cx| match answer {
                Ok((context, info)) => this.show(Shown::Value { context, info, input: None }, window, cx),
                Err(error) => {
                    this.error = Some(error);
                    this.show(Shown::Ask(None), window, cx);
                }
            });
            if let Err(error) = shown {
                log::debug!("Value closed before it was read: {error}");
            }
        }));
        cx.notify();
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        let Shown::Value { context, input: Some(input), .. } = &self.shown else { return };
        if self.ticket.is_some() { return; }
        let value = input.read(cx).value().trim().to_owned();
        let (context, expression) = (context.clone(), self.query.expression.clone());
        match self.workspace.update(cx, |workspace, cx| workspace.write_value(context, expression, value, cx)) {
            Ok(Ok(ticket)) => {
                self.error = None;
                self.ticket = Some(ticket);
            }
            Ok(Err(reason)) => self.error = Some(reason),
            Err(error) => log::debug!("Debug workspace closed before a value was set: {error}"),
        }
        cx.notify();
    }

    fn follow(&mut self, workspace: &Entity<DebugWorkspace>, window: &mut Window, cx: &mut Context<Self>) {
        let (outcome, stop) = {
            let workspace = workspace.read(cx);
            let outcome = workspace.snapshot().value_outcome.as_ref().filter(|outcome| self.ticket.is_some_and(|ticket| outcome.ticket >= ticket));
            (outcome.map(|outcome| outcome.result.clone()), stop_of(workspace, &self.query.selection.core_role))
        };
        match outcome {
            Some(Ok(_)) => return self.close(window, cx),
            Some(Err(error)) => {
                self.ticket = None;
                self.error = Some(error);
                cx.notify();
            }
            None => {}
        }
        if stop.is_none() || stop != self.stop { self.close(window, cx); }
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let focused = self.focus.contains_focused(window, cx);
        let Some(editor) = self.editor.upgrade() else { return };
        editor.update(cx, |editor, cx| editor.hide_external_hover(cx));
        if focused { editor.focus_handle(cx).focus(window, cx); }
    }
}

fn stop_of(workspace: &DebugWorkspace, role: &CoreRole) -> Option<u64> {
    let connection = workspace.snapshot().connection.as_ref().filter(|connection| connection.synchronized())?;
    connection.cores().get(role).filter(|core| core.state == RunState::Halted).map(|core| core.stop_id)
}

impl Render for ValuePopup {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = current_palette(cx);
        let type_name = match &self.shown {
            Shown::Value { info, .. } => info.type_name.clone(),
            _ => None,
        };
        let head = div().flex().items_center().gap(sp(6.))
            .child(div().font_family(MONO_FONT).text_color(p.accent).child(self.query.label.clone()))
            .children(type_name.map(|name| div().font_family(MONO_FONT).text_color(p.text_dim).truncate().child(name)))
            .children(self.core.as_ref().map(|core| image_badge(core, &p)));
        let body = match &self.shown {
            Shown::Reading => div().text_color(p.text_dim).child("Reading…"),
            Shown::Ask(address) => {
                let place = address.map(|address| format!(" at 0x{address:08x}")).unwrap_or_default();
                div().flex().items_center().gap(sp(8.))
                    .child(div().min_w_0().text_color(p.text_dim).child(format!("Not read yet{place}: reading a hardware register can change it")))
                    .child(button("source-value-read", "Read", &p).flex_shrink_0().on_click(cx.listener(|this, _, window, cx| this.read_anyway(window, cx))))
            }
            Shown::Value { input: Some(input), .. } => div().flex().items_center().gap(sp(6.))
                .child(div().debug_selector(|| "source-value-input".into()).w(sp(180.)).font_family(MONO_FONT).child(Input::new(input).small()))
                .child(button("source-value-set", if self.ticket.is_some() { "Setting…" } else { "Set" }, &p)
                    .on_click(cx.listener(|this, _, _, cx| this.submit(cx)))),
            Shown::Value { info, .. } => div().debug_selector(|| "source-value-text".into()).max_h(sp(160.)).overflow_hidden()
                .font_family(MONO_FONT).text_color(p.text).child(info.value.clone().unwrap_or_default()),
        };
        div().id("source-value").debug_selector(|| "source-value".into()).track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &gpui_component::input::Escape, window, cx| this.close(window, cx)))
            .on_action(|_: &gpui_component::input::Enter, _, cx| cx.stop_propagation())
            .flex().flex_col().gap(sp(5.)).p(sp(8.)).max_w(sp(420.)).text_size(sp(12.)).text_color(p.text)
            .child(head)
            .child(body)
            .children(self.error.clone().map(|error| div().whitespace_normal().text_color(p.danger).child(error)))
    }
}

#[cfg(test)]
mod tests {
    use super::{Check, Shown, ValuePopup, editable_text, number_of, symbol_of};
    use crate::{inline_watch::tests::two_halted_cores, native_source::SourceView, source_syntax::tests::{CODE, c_named}};
    use bkpt_debug_model::{config::ImageId, InspectionContext, RunState, ValueInfo};
    use editor::ExternalHover;
    use gpui::{AppContext as _, Entity, Focusable as _, Task, TestAppContext, VisualTestContext};
    use std::rc::Rc;

    #[test]
    fn a_printed_value_becomes_what_can_be_written() {
        for (printed, text) in [
            ("4", Some("4")), ("-1.5", Some("-1.5")), ("65 'A'", Some("65")), ("39 '\\''", Some("39")), ("true", Some("true")),
            ("0x20000009 <rx+1> \"\\002\"", Some("0x20000009")),
            ("{...}", None), ("[16]", None), ("<optimized out>", None), ("", None),
        ] {
            assert_eq!(editable_text(printed), text, "{printed}");
        }
    }

    #[test]
    fn an_address_names_the_variable_it_is_in() {
        assert_eq!(symbol_of("0x20000010 <counter>").as_deref(), Some("counter"));
        assert_eq!(symbol_of("0x20000014 <huart+4>").as_deref(), Some("huart"));
        assert_eq!(symbol_of("0x20000014 <demo::motor::SPEED>").as_deref(), Some("SPEED"));
        assert_eq!(symbol_of("0x40011004"), None);
        assert_eq!(number_of("0x20000014 <huart+4>"), Some(0x2000_0014));
        assert_eq!(number_of("0x40011004"), Some(0x4001_1004));
        assert_eq!(number_of("<optimized out>"), None);
    }

    #[gpui::test]
    fn each_view_reads_from_the_frame_of_its_own_core(cx: &mut TestAppContext) {
        let (session, mut cx) = two_halted_cores(cx);
        let cx = &mut cx;
        let ask = |view: &Entity<SourceView>, place: &str, word: &str, cx: &mut VisualTestContext| {
            session.workspace.read_with(cx, |workspace, cx| {
                let buffer = view.read(cx).editor.read(cx).buffer().read(cx).as_singleton().unwrap();
                let position = buffer.read(cx).anchor_before(CODE.find(place).unwrap() + place.find(word).unwrap());
                workspace.value_query(&session.path, view, position, cx).map(|query| {
                    assert_eq!(query.selection.frame, 0);
                    (query.selection.core_role.0, query.expression, query.check)
                })
            })
        };
        let found = |core: &str, expression: &str, check| Some((core.to_owned(), expression.to_owned(), check));
        let (left, right) = (&session.left, &session.right);
        // `left` stands in `work`, `right` in `other`.
        assert_eq!(ask(left, "int first", "first", cx), found("left", "first", Check::Nothing));
        assert_eq!(ask(right, "int first", "first", cx), None, "`work` does not run on this core");
        assert_eq!(ask(left, "= counter,", "counter", cx), found("left", "counter", Check::Address), "it could be a macro");
        assert_eq!(ask(left, "handle->state", "state", cx), found("left", "handle->state", Check::Address));
        assert_eq!(ask(right, "handle->state", "state", cx), None);
        assert_eq!(ask(right, "box.counter +", "counter", cx), found("right", "box.counter", Check::Nothing));
        assert_eq!(ask(left, "return shared", "shared", cx), None, "a parameter of a function that does not run here");
        assert_eq!(ask(left, "box.counter + counter", "+ counter", cx), None);
        assert_eq!(ask(left, " counter;\n}", "counter", cx), found("left", "'main.c'::counter", Check::Nothing));

        let buffer = left.read_with(cx, |view, cx| view.editor.read(cx).buffer().read(cx).as_singleton().unwrap());
        let language = |name, cx: &mut VisualTestContext| {
            buffer.update(cx, |buffer, cx| buffer.set_language(Some(c_named(name)), cx));
            cx.run_until_parked();
        };
        language("C++", cx);
        assert_eq!(ask(left, "int first", "first", cx), found("left", "first", Check::Address), "it could be a reference");
        assert_eq!(ask(left, " counter;\n}", "counter", cx), found("left", "'main.c'::counter", Check::Nothing));
        language("C", cx);

        session.workspace.update(cx, |workspace, _| {
            let connection = workspace.live.snapshot.connection.as_ref().unwrap();
            let mut setup = workspace.live.setup.as_ref().unwrap().session.clone();
            for core in &mut setup.cores {
                let mut boot = core.images[0].clone();
                boot.id = ImageId("boot".into());
                core.images.push(boot);
            }
            let mut model = bkpt_debug_model::DebugSession::new(setup).unwrap();
            let mut cores: Vec<_> = connection.cores().values().cloned().collect();
            for core in &mut cores {
                if core.role.0 == "left" { core.state = RunState::Running; }
                core.artifacts.insert("boot".into(), "build".into());
            }
            model.connect("session".into(), 0, cores).unwrap();
            workspace.live.snapshot.connection = model.connection().cloned();
        });
        assert_eq!(ask(left, "int first", "first", cx), None, "a running core shows no values");
        assert_eq!(ask(right, "volatile int counter", "counter", cx), found("right", "counter", Check::Variable), "Toolkit picks the image");

        // Of the other languages it binds no names, so the frame has to be where the name means the same.
        language("C++", cx);
        assert_eq!(ask(right, "volatile int counter", "counter", cx), found("right", "counter", Check::Variable));
        assert_eq!(ask(right, "static int shared", "shared", cx), None, "`other` has a parameter of this name");
        session.workspace.update(cx, |workspace, _| {
            let halt = workspace.code_sources.state.cores.get_mut(&"right".into()).unwrap().halt.as_mut().unwrap();
            halt.path = halt.path.replace("main.c", "motor.c");
        });
        assert_eq!(ask(right, "volatile int counter", "counter", cx), None, "another file can have its own `counter`");
    }

    #[gpui::test]
    fn the_field_takes_the_keys_until_the_core_runs(cx: &mut TestAppContext) {
        let (session, mut cx) = two_halted_cores(cx);
        let cx = &mut cx;
        let shown = Rc::new(std::cell::RefCell::new(None));
        let (workspace, path) = (session.workspace.clone(), session.path.clone());
        session.document.update(cx, |document, cx| document.set_hover(Rc::new({
            let shown = shown.clone();
            move |view, position, window, cx| {
                let Some(query) = workspace.read(cx).value_query(&path, view, position, cx) else { return Task::ready(None) };
                let context = InspectionContext {
                    incarnation: 0, session_id: "session".into(), endpoint: "ap0".into(), selection: query.selection.clone(),
                    state_revision: 1, stop_id: 1, source_revision: 1, artifacts: Default::default(),
                };
                let info = ValueInfo { value: Some("65 'A'".into()), type_name: Some("char".into()), address: None, size: Some(1), image_id: None };
                let (range, editor) = (query.range.clone(), view.read(cx).editor.downgrade());
                let popup = cx.new(|cx| ValuePopup::new(workspace.clone(), editor, query, Shown::Value { context, info, input: None }, window, cx));
                *shown.borrow_mut() = Some(popup.clone());
                Task::ready(Some(ExternalHover { range, focus: popup.read(cx).focus.clone(), view: popup.into() }))
            }
        }), cx));
        let editor = session.left.read_with(cx, |view, _| view.editor.clone());
        let row = cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
            editor.focus_handle(cx).focus(window, cx);
            editor.update(cx, |editor, cx| {
                let snapshot = editor.snapshot(window, cx);
                let word = snapshot.buffer_snapshot().anchor_after(multi_buffer::MultiBufferOffset(CODE.find("first").unwrap()));
                editor.last_bounds().unwrap().origin + editor.to_pixel_point(word, &snapshot, window, cx).unwrap()
            })
        });
        let field = |cx: &mut VisualTestContext| cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
            window.debug_element_bounds("source-value-input")
        });
        // The gutter is left of the text, and its width depends on the font.
        for step in 0..40 {
            cx.simulate_mouse_move(row + gpui::point(gpui::px(10. + 5. * step as f32), gpui::px(6.)), None, Default::default());
            cx.executor().advance_clock(std::time::Duration::from_secs(1));
            cx.run_until_parked();
            if shown.borrow().as_ref().is_some_and(|popup| popup.read_with(cx, |popup, _| popup.query.label == "first")) { break; }
        }
        let input = field(cx).expect("the value is in the popup");

        cx.simulate_click(input.center(), Default::default());
        cx.simulate_input("1");
        let popup = shown.borrow().clone().unwrap();
        popup.read_with(cx, |popup, cx| {
            let Shown::Value { input: Some(input), .. } = &popup.shown else { panic!("no field") };
            assert!(input.read(cx).value().contains('1') && input.read(cx).value().contains("65"), "{}", input.read(cx).value());
        });
        assert_eq!(editor.read_with(cx, |editor, cx| editor.text(cx)), CODE, "the code behind the popup stays as it is");
        // The pointer may leave while somebody types.
        cx.simulate_mouse_move(gpui::point(gpui::px(1.), gpui::px(1.)), None, Default::default());
        cx.executor().advance_clock(std::time::Duration::from_secs(5));
        cx.run_until_parked();
        assert!(field(cx).is_some());

        popup.update(cx, |popup, _| popup.shown = Shown::Ask(Some(0x4001_1004)));
        assert!(field(cx).is_none());
        cx.update(|window, _| {
            let [popup, read] = ["source-value", "source-value-read"].map(|part| window.debug_element_bounds(part).unwrap());
            assert_eq!(popup.intersect(&read), read, "the button is wholly inside the popup {popup:?}");
        });
        popup.update_in(cx, |popup, window, cx| popup.focus.focus(window, cx));

        session.workspace.update(cx, |workspace, cx| {
            workspace.live.snapshot.connection = None;
            cx.notify();
        });
        cx.run_until_parked();
        assert!(field(cx).is_none(), "a value of a core that went on is not shown");
        cx.update(|window, cx| assert!(editor.focus_handle(cx).is_focused(window)));
    }
}
