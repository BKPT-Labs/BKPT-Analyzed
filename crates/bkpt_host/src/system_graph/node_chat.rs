// SPDX-License-Identifier: GPL-3.0-or-later

//! The chat box of one node. Its chat button dims the graph, grows the node
//! and opens a box whose message starts a new agent thread about that node.
//! Inside the node the same box is a field under the picture of its layer.

use super::{
    SystemGraphView,
    chat_panel::{self, ContextChip},
};
use gpui::{prelude::*, *};
use gpui_component::{
    Sizable,
    button::{Button, ButtonVariants},
    input::{Enter, Escape, Input, InputState, Position},
};
use std::{
    cell::Cell,
    collections::HashMap,
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant},
};
use util::ResultExt as _;
use va_gpui_kit::theme::{alpha, current_palette, sp};

/// How long the graph takes to dim and the node to grow.
const OPENING: Duration = Duration::from_millis(140);
/// How much larger the node is drawn while its box is open.
const GROWTH: f32 = 0.12;
/// The least zoom the node grows to, so that it reads in a picture fitted small.
const READABLE: f32 = 1.;
const DIM: f32 = 0.62;
const BOX_WIDTH: f32 = 340.;
/// The room the box asks for under its node before it goes above it.
const BOX_ROOM: f32 = 150.;
const GAP: f32 = 6.;
const EDGE: f32 = 8.;
/// The room of the field under a layer. It grows over the picture, which
/// stays where it is while the engineer writes.
const FIELD_HEIGHT: f32 = 36.;
const FIELD_WIDTH: f32 = 760.;
/// Nodes whose unsent words are kept; the oldest go first. Every layer has a
/// field, so that a walk through a design can leave words in many.
const MAX_UNSENT: usize = 64;

#[derive(Default)]
pub(super) struct State {
    open: Option<NodeChat>,
    /// The field under the open layer, in each window that shows one.
    fields: Vec<Field>,
    /// Words boxes closed with, unsent, oldest first. The next box on such
    /// a node starts with them, and so does the field inside it.
    unsent: Vec<Unsent>,
    /// The design all of these are of, and what was unsent in the ones that
    /// were open before: another one can have modules of the same names.
    design: Option<PathBuf>,
    elsewhere: HashMap<PathBuf, Vec<Unsent>>,
    /// What had the keyboard when the last message left its box. If that
    /// message fails, its box takes the keyboard again only from there.
    sent_focus: Option<FocusHandle>,
}

struct NodeChat {
    chip: ContextChip,
    /// Which card of the picture the box is on, when its button opened it:
    /// a picture can draw one module on two cards.
    place: Option<usize>,
    /// The window the box took the keyboard in.
    window: AnyWindowHandle,
    input: Entity<InputState>,
    /// The box itself, to tell whether the keyboard is anywhere in it.
    focus: FocusHandle,
    opened: Instant,
    error: Option<SharedString>,
    /// What had the keyboard before the box took it.
    focus_before: Option<FocusHandle>,
    /// Set by the picture that drew the node in this frame. A box whose node
    /// is no longer drawn closes, so the graph never stays dimmed without it.
    drawn: Rc<Cell<bool>>,
}

/// The chat field of the layer a window shows.
struct Field {
    chip: ContextChip,
    window: AnyWindowHandle,
    input: Entity<InputState>,
    error: Option<SharedString>,
}

impl State {
    /// Puts the words written about the design before this one aside, and
    /// brings back those about this one.
    fn turn_to(&mut self, design: &Path) {
        let left = std::mem::take(&mut self.unsent);
        if let Some(before) = self.design.replace(design.to_path_buf())
            && !left.is_empty()
        {
            self.elsewhere.insert(before, left);
        }
        self.unsent = self.elsewhere.remove(design).unwrap_or_default();
    }

    /// Where words about something of `design` wait, when another design than
    /// that is open.
    fn waiting_in(&mut self, design: Option<&Path>) -> Option<&mut Vec<Unsent>> {
        let design = design.filter(|design| self.design.as_deref() != Some(*design))?;
        Some(self.elsewhere.entry(design.to_path_buf()).or_default())
    }

    fn field(&self, window: &Window) -> Option<&Field> {
        self.fields.iter().find(|field| field.window == window.window_handle())
    }

    fn in_window(&self, window: &Window) -> Option<&NodeChat> {
        self.open.as_ref().filter(|chat| chat.window == window.window_handle())
    }
}

#[derive(Debug, PartialEq)]
struct Unsent {
    key: String,
    text: String,
    error: Option<SharedString>,
}

fn asks_about(chip: &ContextChip) -> String {
    match &chip.title {
        Some(title) => format!("Ask about {title} in {}", chip.name),
        None => format!("Ask about {}", chip.label),
    }
}

/// What a box closing with `text` leaves for the next box on its node:
/// nothing when it is empty.
fn kept(key: &str, text: &str, error: Option<SharedString>) -> Option<Unsent> {
    (!text.trim().is_empty()).then(|| Unsent { key: key.to_owned(), text: text.to_owned(), error })
}

/// Puts `unsent` with the kept words, in place of older words of its node.
fn keep(all: &mut Vec<Unsent>, unsent: Unsent) {
    all.retain(|other| other.key != unsent.key);
    all.push(unsent);
    if all.len() > MAX_UNSENT {
        all.remove(0);
    }
}

/// What was not sent, and after it what the engineer wrote since.
fn with_since(text: &str, since: &str) -> String {
    if since.trim().is_empty() { text.to_owned() } else { format!("{text}\n{since}") }
}

/// Puts `unsent` with the kept words, after those of its node that wait there.
/// A box or a field takes what waits when it opens, so that they come from
/// another window or from a message that failed meanwhile.
fn keep_with(all: &mut Vec<Unsent>, mut unsent: Unsent) {
    if let Some(waiting) = take(all, &unsent.key) {
        if waiting.text != unsent.text {
            unsent.text = with_since(&waiting.text, &unsent.text);
        }
        unsent.error = unsent.error.or(waiting.error);
    }
    keep(all, unsent);
}

/// Puts the words of a message that was not sent back with the kept ones.
fn give_back(all: &mut Vec<Unsent>, key: &str, text: &str, error: SharedString) {
    let since = take(all, key).map(|unsent| unsent.text).unwrap_or_default();
    if let Some(unsent) = kept(key, &with_since(text, &since), Some(error)) {
        keep(all, unsent);
    }
}

/// Takes the words kept for the node of `key`.
fn take(all: &mut Vec<Unsent>, key: &str) -> Option<Unsent> {
    let position = all.iter().position(|unsent| unsent.key == key)?;
    Some(all.remove(position))
}

/// What a picture needs to draw the node whose chat box is open.
#[derive(Clone)]
pub(super) struct Shown {
    /// The key of the chip the box is about.
    key: String,
    place: Option<usize>,
    /// From 0 as the box opens to 1 once the node has grown.
    progress: f32,
    input: Entity<InputState>,
    focus: FocusHandle,
    error: Option<SharedString>,
    radius: f32,
    drawn: Rc<Cell<bool>>,
}

impl Shown {
    /// Whether the box belongs on the card at `place` that stands for the
    /// node of `key`: the card its button was on, else the first one drawn.
    pub(super) fn is_on(&self, key: &str, place: usize) -> bool {
        !self.drawn.get() && self.key == key && self.place.is_none_or(|own| own == place)
    }

    /// The zoom the node is drawn at now, in a picture drawn at `picture`.
    pub(super) fn zoom(&self, picture: f32) -> f32 {
        picture + (grown(picture) - picture) * self.progress
    }
}

/// The zoom a node ends at when its box is open in a picture at `picture`.
fn grown(picture: f32) -> f32 {
    (picture * (1. + GROWTH)).max(READABLE)
}

/// Where the grown node is, from the top left corner of the picture's area,
/// and how large that area is.
pub(super) struct Spot {
    pub(super) node: Bounds<Pixels>,
    pub(super) area: Size<Pixels>,
}

/// Whether the box goes above its node, and how far right of the node's left
/// edge it starts, so that it stays inside the area where it can.
fn placement(spot: &Spot, width: Pixels, room: Pixels, edge: Pixels) -> (bool, Pixels) {
    let below = spot.area.height - spot.node.bottom();
    let above = below < room && spot.node.top() > below;
    let furthest = (spot.area.width - width - edge).max(edge);
    let left = spot.node.left().clamp(edge, furthest);
    (above, left - spot.node.left())
}

fn eased(elapsed: Duration, length: Duration) -> f32 {
    let time = (elapsed.as_secs_f32() / length.as_secs_f32()).clamp(0., 1.);
    1. - (1. - time).powi(3)
}

impl SystemGraphView {
    /// The chat button of the card at `place` was clicked.
    pub(super) fn open_node_chat(
        &mut self,
        chip: ContextChip,
        place: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_node_chat_with(chip, place, "", window, cx);
    }

    /// The same with `words` in it, ready to send. Words the engineer typed
    /// there before stay instead.
    pub(super) fn open_node_chat_with(
        &mut self,
        chip: ContextChip,
        place: usize,
        words: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(chat) = self.node_chat.in_window(window).filter(|chat| chat.chip.key == chip.key) {
            if chat.input.read(cx).value().trim().is_empty() && !words.is_empty() {
                chat.input.clone().update(cx, |input, cx| input.set_value(words.to_owned(), window, cx));
            }
            return;
        }
        if let Some(previous) = self.node_chat.open.take_if(|chat| chat.window != window.window_handle()) {
            self.keep_unsent(previous, cx);
        }
        let (text, error) = match take(&mut self.node_chat.unsent, &chip.key) {
            Some(unsent) => (unsent.text, unsent.error),
            None => (words.to_owned(), None),
        };
        self.show_node_chat(chip, Some(place), &text, error, true, window, cx);
    }

    #[allow(clippy::too_many_arguments)]
    fn show_node_chat(
        &mut self,
        chip: ContextChip,
        place: Option<usize>,
        text: &str,
        error: Option<SharedString>,
        take_keyboard: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let placeholder = asks_about(&chip);
        let input = cx.new(|cx| {
            InputState::new(window, cx).auto_grow(1, 6).placeholder(placeholder).default_value(text.to_owned())
        });
        let replaced = self.node_chat.open.take();
        let mut focus_before = None;
        if take_keyboard {
            focus_before = match &replaced {
                Some(replaced) => replaced.focus_before.clone(),
                None => window.focused(cx),
            };
            // After the words it opened with, which the engineer goes on from.
            input.update(cx, |state, cx| state.set_cursor_position(Position::new(u32::MAX, u32::MAX), window, cx));
        }
        if let Some(replaced) = replaced {
            self.keep_unsent(replaced, cx);
        }
        self.node_chat.open = Some(NodeChat {
            chip,
            place,
            window: window.window_handle(),
            input,
            focus: cx.focus_handle(),
            opened: Instant::now(),
            error,
            focus_before,
            drawn: Rc::new(Cell::new(false)),
        });
        cx.notify();
    }

    /// Keeps the words of a box that closes without sending them. Returns
    /// where the keyboard goes back to, if the box has it.
    fn keep_unsent(&mut self, chat: NodeChat, cx: &App) -> Option<FocusHandle> {
        let text = chat.input.read(cx).value();
        if let Some(unsent) = kept(&chat.chip.key, text.as_ref(), chat.error) {
            keep_with(&mut self.node_chat.unsent, unsent);
        }
        chat.focus_before
    }

    /// Whether the box has the keyboard in `window`. The view can be drawn
    /// in two windows of one project; the box took it in one of them.
    fn has_keyboard(chat: &NodeChat, window: &Window, cx: &App) -> bool {
        chat.window == window.window_handle()
            && (chat.focus.contains_focused(window, cx) || chat.input.focus_handle(cx).is_focused(window))
    }

    /// Escape or a click beside the box: it closes, and its words wait for
    /// the next box on that node.
    pub(super) fn close_node_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(chat) = self.node_chat.open.take_if(|chat| chat.window == window.window_handle()) else {
            return;
        };
        let had_keyboard = Self::has_keyboard(&chat, window, cx);
        // The keyboard goes back where it was, unless the engineer has
        // moved it elsewhere since.
        if let Some(before) = self.keep_unsent(chat, cx).filter(|_| had_keyboard) {
            before.focus(window, cx);
        }
        cx.notify();
    }

    /// The field under the open layer, which `chip` names as the chat button
    /// on its card does.
    pub(super) fn layer_chat(&mut self, chip: ContextChip, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let handle = window.window_handle();
        match self.node_chat.fields.iter_mut().find(|field| field.window == handle && field.chip.key == chip.key) {
            Some(field) if field.chip == chip => {}
            Some(field) => {
                let placeholder = asks_about(&chip);
                field.chip = chip;
                field.input.clone().update(cx, |input, cx| input.set_placeholder(placeholder, window, cx));
            }
            None => self.show_layer_chat(chip, window, cx),
        }
        let p = current_palette(cx);
        let field = self.node_chat.field(window).map(|field| (field.input.clone(), field.error.clone()));
        let radius = self.view_radius;
        div()
            .debug_selector(|| "system-layer-chat".into())
            .relative()
            .flex_none()
            .w_full()
            .max_w(sp(FIELD_WIDTH))
            .mx_auto()
            .h(sp(FIELD_HEIGHT))
            .children(field.map(|(input, error)| {
                div()
                    .id("system-layer-chat-box")
                    .absolute()
                    .bottom_0()
                    .left_0()
                    .w_full()
                    .occlude()
                    // As in the box on a node: before the input sees it.
                    .capture_action(cx.listener({
                        let input = input.clone();
                        move |view, enter: &Enter, window, cx| {
                            if !enter.secondary {
                                cx.stop_propagation();
                                view.send_chat(input.clone(), window, cx);
                            }
                        }
                    }))
                    .p(sp(4.))
                    .flex()
                    .flex_col()
                    .gap(sp(4.))
                    .rounded(sp(radius))
                    .border_1()
                    .border_color(if error.is_some() { p.danger } else { p.border })
                    .bg(p.surface)
                    .children(error.map(|error| {
                        div()
                            .debug_selector(|| "system-layer-chat-error".into())
                            .px(sp(4.))
                            .text_size(sp(11.))
                            .text_color(p.danger)
                            .child(error)
                    }))
                    .child(
                        div()
                            .flex()
                            .items_end()
                            .gap(sp(6.))
                            .child(div().flex_1().min_w_0().child(Input::new(&input).small().appearance(false)))
                            .child(
                                Button::new("system-layer-chat-send")
                                    .small()
                                    .label("Send")
                                    .debug_selector(|| "system-layer-chat-send".into())
                                    .tooltip("Starts a new agent thread about this layer (Enter)")
                                    .on_click(cx.listener(move |view, _, window, cx| view.send_chat(input.clone(), window, cx))),
                            ),
                    )
            }))
            .into_any_element()
    }

    /// Another layer is open in `window`. The words for the one before wait
    /// for the next box or field about it.
    fn show_layer_chat(&mut self, chip: ContextChip, window: &mut Window, cx: &mut Context<Self>) {
        let open = cx.windows();
        let (left, kept_open): (Vec<Field>, Vec<Field>) = std::mem::take(&mut self.node_chat.fields)
            .into_iter()
            .partition(|field| field.window == window.window_handle() || !open.contains(&field.window));
        self.node_chat.fields = kept_open;
        for field in left {
            self.keep_field(field, cx);
        }
        let (text, error) = take(&mut self.node_chat.unsent, &chip.key).map_or_else(Default::default, |unsent| (unsent.text, unsent.error));
        let placeholder = asks_about(&chip);
        let input = cx.new(|cx| InputState::new(window, cx).auto_grow(1, 6).placeholder(placeholder).default_value(text));
        self.node_chat.fields.push(Field { chip, window: window.window_handle(), input, error });
    }

    fn send_node_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(chat) = self.node_chat.in_window(window) {
            self.send_chat(chat.input.clone(), window, cx);
        }
    }

    /// Sends the words in `input`, of the open box or of a layer's field.
    fn send_chat(&mut self, input: Entity<InputState>, window: &mut Window, cx: &mut Context<Self>) {
        let of_box = self.node_chat.open.iter().map(|chat| (&chat.input, &chat.chip));
        let mut all = of_box.chain(self.node_chat.fields.iter().map(|field| (&field.input, &field.chip)));
        let Some(chip) = all.find(|(own, _)| **own == input).map(|(_, chip)| chip.clone()) else {
            return;
        };
        let text = input.read(cx).value().trim().to_owned();
        if text.is_empty() {
            return;
        }
        let Some(page) = chat_panel::chat_page(self, cx) else {
            self.node_chat_error(&input, "The agent chat of this project is not open.".into(), window, cx);
            return;
        };
        let graph = cx.weak_entity();
        // The chat page reads this view, which is being updated now.
        window.defer(cx, move |window, cx| {
            let sent = page.update(cx, |page, cx| page.ask(text, Rc::from([chip]), window, cx));
            graph
                .update(cx, |graph, cx| match sent {
                    Ok(()) => graph.node_chat_sent(&input, window, cx),
                    Err(error) => graph.node_chat_error(&input, error.into(), window, cx),
                })
                .log_err();
        });
    }

    /// The message is on its way: the box closes and keeps nothing.
    fn node_chat_sent(&mut self, input: &Entity<InputState>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(field) = self.node_chat.fields.iter_mut().find(|field| &field.input == input) {
            field.error = None;
            input.update(cx, |input, cx| input.set_value("", window, cx));
            cx.notify();
            return;
        }
        let Some(chat) = self.node_chat.open.take_if(|chat| &chat.input == input) else {
            return;
        };
        if Self::has_keyboard(&chat, window, cx)
            && let Some(before) = &chat.focus_before
        {
            before.focus(window, cx);
        }
        self.node_chat.sent_focus = window.focused(cx);
        cx.notify();
    }

    /// The message was refused at once: its words stay in the box, under
    /// the reason, and the keyboard is in them again after a click on Send.
    fn node_chat_error(
        &mut self,
        input: &Entity<InputState>,
        error: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(field) = self.node_chat.fields.iter_mut().find(|field| &field.input == input) {
            field.error = Some(error);
            cx.notify();
            return;
        }
        let Some(chat) = self.node_chat.open.as_mut().filter(|chat| &chat.input == input) else {
            return;
        };
        chat.error = Some(error);
        if chat.window == window.window_handle() {
            input.update(cx, |state, cx| state.focus(window, cx));
        }
        cx.notify();
    }

    /// A message that left its box failed before it reached the agent. With
    /// the graph `visible` and no other box open, its box opens again with
    /// the words and the reason, and takes the keyboard only if it is still
    /// where the box left it. Otherwise the words wait for the next box on
    /// that node and the reason is shown with the view's other errors. They
    /// wait in their own `design` where another one is open by now.
    pub(crate) fn node_chat_failed(
        &mut self,
        (chip, design): (ContextChip, Option<PathBuf>),
        text: &str,
        error: String,
        visible: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(waiting) = self.node_chat.waiting_in(design.as_deref()) {
            let name = design.as_deref().and_then(Path::file_name).unwrap_or_default().to_string_lossy();
            self.error = Some(not_sent(&format!("{} in {name}", chip.label), &error));
            give_back(waiting, &chip.key, text, error.into());
            cx.notify();
            return;
        }
        let of_layer = |field: &&mut Field| field.window == window.window_handle() && field.chip.key == chip.key;
        if let Some(field) = self.node_chat.fields.iter_mut().find(of_layer) {
            let words = with_since(text, field.input.read(cx).value().as_ref());
            field.error = Some(error.into());
            field.input.clone().update(cx, |input, cx| input.set_value(words, window, cx));
            cx.notify();
            return;
        }
        if visible && self.node_chat.open.is_none() {
            let take_keyboard = window.focused(cx) == self.node_chat.sent_focus;
            let since = take(&mut self.node_chat.unsent, &chip.key).map(|unsent| unsent.text).unwrap_or_default();
            self.show_node_chat(chip, None, &with_since(text, &since), Some(error.into()), take_keyboard, window, cx);
            return;
        }
        self.error = Some(not_sent(&chip.label, &error));
        give_back(&mut self.node_chat.unsent, &chip.key, text, error.into());
        cx.notify();
    }

    /// The design that what is written now is about.
    pub(super) fn chat_design(&self) -> Option<PathBuf> {
        self.node_chat.design.clone()
    }

    pub(super) fn has_node_chat(&self) -> bool {
        self.node_chat.open.is_some()
    }

    /// The open chat box, for the picture that draws its node. While the box
    /// opens this keeps the frames coming.
    pub(super) fn node_chat_shown(&self, window: &mut Window, cx: &App) -> Option<Shown> {
        let chat = self.node_chat.in_window(window)?;
        let progress = if cx.reduce_motion() { 1. } else { eased(chat.opened.elapsed(), OPENING) };
        if progress < 1. {
            window.request_animation_frame();
        }
        Some(Shown {
            key: chat.chip.key.clone(),
            place: chat.place,
            progress,
            input: chat.input.clone(),
            focus: chat.focus.clone(),
            error: chat.error.clone(),
            radius: self.view_radius,
            drawn: chat.drawn.clone(),
        })
    }

    pub(super) fn begin_node_chat_frame(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.chats_of_design(window, cx);
        if let Some(chat) = self.node_chat.in_window(window) {
            chat.drawn.set(false);
        }
    }

    /// Puts away what was written about another design than the open one, and
    /// brings back what was about this one.
    fn chats_of_design(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((design, _)) = self.document.source_identity() else { return };
        if self.node_chat.design.as_deref() == Some(design) {
            return;
        }
        let design = design.to_path_buf();
        for field in std::mem::take(&mut self.node_chat.fields) {
            self.keep_field(field, cx);
        }
        if let Some(chat) = self.node_chat.open.take() {
            let had_keyboard = Self::has_keyboard(&chat, window, cx);
            if let Some(before) = self.keep_unsent(chat, cx).filter(|_| had_keyboard) {
                window.defer(cx, move |window, cx| before.focus(window, cx));
            }
        }
        self.node_chat.turn_to(&design);
    }

    /// Keeps the words of a field that goes away.
    fn keep_field(&mut self, field: Field, cx: &App) {
        if let Some(unsent) = kept(&field.chip.key, field.input.read(cx).value().as_ref(), field.error) {
            keep_with(&mut self.node_chat.unsent, unsent);
        }
    }

    /// The dimmed layer over the whole view, under the node and its box. A
    /// click on it closes the box. A box whose node this frame did not draw
    /// closes here, and its words wait for the next box on that node.
    pub(super) fn node_chat_scrim(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.node_chat.in_window(window)?;
        if let Some(chat) = self.node_chat.open.take_if(|chat| !chat.drawn.get()) {
            let had_keyboard = Self::has_keyboard(&chat, window, cx);
            // A failed message came back to a node that is not in the picture.
            if let Some(error) = &chat.error
                && self.error.is_none()
            {
                self.error = Some(not_sent(&chat.chip.label, error));
                // This frame's error row is already built.
                window.request_animation_frame();
            }
            if let Some(before) = self.keep_unsent(chat, cx).filter(|_| had_keyboard) {
                window.defer(cx, move |window, cx| before.focus(window, cx));
            }
        }
        let shown = self.node_chat_shown(window, cx)?;
        let p = current_palette(cx);
        Some(
            div()
                .absolute()
                .inset_0()
                .child(
                    deferred(
                        div()
                            .id("system-node-chat-scrim")
                            .debug_selector(|| "system-node-chat-scrim".into())
                            .size_full()
                            .occlude()
                            .bg(alpha(p.bg, DIM * shown.progress))
                            .on_click(cx.listener(|view, _, window, cx| view.close_node_chat(window, cx))),
                    )
                    .with_priority(1),
                )
                .into_any_element(),
        )
    }
}

fn not_sent(label: &str, error: &str) -> String {
    format!("The message about {label} was not sent: {error} Its words are in that node's chat box.")
}

#[cfg(feature = "automation")]
impl SystemGraphView {
    pub(crate) fn node_chat_report(&self, cx: &App) -> serde_json::Value {
        let unsent: Vec<serde_json::Value> = self
            .node_chat
            .unsent
            .iter()
            .map(|unsent| {
                serde_json::json!({
                    "key": unsent.key,
                    "text": unsent.text,
                    "error": unsent.error.as_ref().map(|error| error.to_string()),
                })
            })
            .collect();
        let fields: Vec<serde_json::Value> = self
            .node_chat
            .fields
            .iter()
            .map(|field| {
                serde_json::json!({
                    "key": field.chip.key,
                    "label": field.chip.label.as_ref(),
                    "text": field.input.read(cx).value().as_ref(),
                    "error": field.error.as_ref().map(|error| error.to_string()),
                })
            })
            .collect();
        match &self.node_chat.open {
            Some(chat) => serde_json::json!({
                "fields": fields,
                "key": chat.chip.key,
                "label": chat.chip.label.as_ref(),
                "text": chat.input.read(cx).value().as_ref(),
                "error": chat.error.as_ref().map(|error| error.to_string()),
                "unsent": unsent,
            }),
            None => serde_json::json!({"fields": fields, "key": null, "unsent": unsent, "view_error": self.error}),
        }
    }

    /// The `graph-chat node-box` automation hook: `text` replaces the words
    /// in the open box, then `submit` sends them as Enter does, or `close`
    /// closes the box as Escape does. With `field` they go to the field under
    /// the open layer.
    pub(crate) fn automate_node_chat(
        &mut self,
        request: &serde_json::Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<serde_json::Value, String> {
        let input = if request["field"].as_bool().unwrap_or(false) {
            self.node_chat.field(window).ok_or("No layer has a chat field in this window")?.input.clone()
        } else {
            self.node_chat.in_window(window).ok_or("No node has its chat box open in this window")?.input.clone()
        };
        if let Some(text) = request["text"].as_str() {
            input.update(cx, |state, cx| state.set_value(text.to_owned(), window, cx));
        }
        if request["submit"].as_bool().unwrap_or(false) {
            self.send_chat(input, window, cx);
        } else if request["close"].as_bool().unwrap_or(false) {
            self.close_node_chat(window, cx);
        }
        Ok(self.node_chat_report(cx))
    }
}

/// The node of the open chat box over the dimmed graph, with the box under
/// it, or above it when there is no room below. `node` is the node as its
/// picture draws it, at the zoom `Shown::zoom` gives; the caller places the
/// result at the node's corner.
pub(super) fn focused(
    shown: &Shown,
    node: impl IntoElement,
    spot: Spot,
    cx: &mut Context<SystemGraphView>,
) -> Deferred {
    shown.drawn.set(true);
    let p = current_palette(cx);
    let (above, shift) = placement(&spot, sp(BOX_WIDTH), sp(BOX_ROOM), sp(EDGE));
    let error = shown.error.clone().map(|error| {
        div()
            .id("system-node-chat-error")
            .debug_selector(|| "system-node-chat-error".into())
            .px(sp(4.))
            .text_size(sp(11.))
            .text_color(p.danger)
            .child(error)
    });
    let chat_box = div()
        .id("system-node-chat")
        .debug_selector(|| "system-node-chat".into())
        .track_focus(&shown.focus)
        .occlude()
        // Before the input sees it: there, Enter first puts a line break
        // where the cursor is. The secondary Enter still does.
        .capture_action(cx.listener(|view, enter: &Enter, window, cx| {
            if !enter.secondary {
                cx.stop_propagation();
                view.send_node_chat(window, cx);
            }
        }))
        .on_action(cx.listener(|view, _: &Escape, window, cx| view.close_node_chat(window, cx)))
        .w(sp(BOX_WIDTH))
        .p(sp(6.))
        .flex()
        .flex_col()
        .gap(sp(4.))
        .rounded(sp(shown.radius))
        .border_1()
        .border_color(p.accent)
        .bg(p.surface)
        .shadow_lg()
        .child(
            div()
                .flex()
                .items_end()
                .gap(sp(6.))
                .child(div().flex_1().min_w_0().child(Input::new(&shown.input).small()))
                .child(
                    Button::new("system-node-chat-send")
                        .small()
                        .primary()
                        .label("Send")
                        .debug_selector(|| "system-node-chat-send".into())
                        .tooltip("Starts a new agent thread about this node (Enter)")
                        .on_click(cx.listener(|view, _, window, cx| view.send_node_chat(window, cx))),
                ),
        )
        .children(error);
    let anchor = div().absolute().left(shift);
    let anchor = if above { anchor.bottom_full().pb(sp(GAP)) } else { anchor.top_full().pt(sp(GAP)) };
    deferred(
        div()
            .relative()
            .child(div().id("system-node-chat-node").occlude().child(node))
            .child(anchor.child(chat_box)),
    )
    .with_priority(2)
}

#[cfg(test)]
mod tests {
    use super::{MAX_UNSENT, Spot, Unsent, eased, give_back, grown, keep, keep_with, kept, placement, take};
    use gpui::{Bounds, point, px, size};
    use std::time::Duration;

    #[gpui::test]
    fn the_open_graph_draft_is_visible_only_in_its_window(cx: &mut gpui::TestAppContext) {
        use super::{ContextChip, InputState, NodeChat, State};
        use gpui::AppContext as _;
        let owner = cx.add_empty_window();
        let state = owner.update(|window, cx| State {
            open: Some(NodeChat {
                chip: ContextChip::module("sensor".into(), "Sensor".into()),
                place: None,
                window: window.window_handle(),
                input: cx.new(|cx| InputState::new(window, cx).default_value("check the clock")),
                focus: cx.focus_handle(),
                opened: std::time::Instant::now(),
                error: None,
                focus_before: None,
                drawn: Default::default(),
            }),
            ..Default::default()
        });
        let owner_handle = owner.update(|window, _| window.window_handle());
        cx.add_empty_window().update(|window, _| assert!(state.in_window(window).is_none()));
        gpui::VisualTestContext::from_window(owner_handle, cx).update(|window, cx| {
            let draft = state.in_window(window).expect("draft in opening window");
            assert_eq!(draft.input.read(cx).value().as_ref(), "check the clock");
        });
    }

    fn spot(x: f32, y: f32) -> Spot {
        Spot {
            node: Bounds::new(point(px(x), px(y)), size(px(180.), px(70.))),
            area: size(px(1000.), px(600.)),
        }
    }

    #[test]
    fn the_box_sits_under_its_node_and_goes_above_only_when_the_room_is_there() {
        let place = |x, y| placement(&spot(x, y), px(340.), px(150.), px(8.));
        assert_eq!(place(100., 100.), (false, px(0.)));
        assert_eq!(place(100., 500.), (true, px(0.)), "30 px under the node is not enough");
        assert_eq!(place(100., 380.), (false, px(0.)), "150 px under the node is");
        // Too little room either way: the side with more of it.
        let low = Spot { node: spot(100., 20.).node, area: size(px(1000.), px(120.)) };
        assert!(!placement(&low, px(340.), px(150.), px(8.)).0);
    }

    #[test]
    fn the_box_keeps_inside_the_area_sideways() {
        let place = |x| placement(&spot(x, 100.), px(340.), px(150.), px(8.)).1;
        assert_eq!(place(900.), px(-248.), "pulled back from the right edge");
        assert_eq!(place(-40.), px(48.), "pushed in from the left edge");
        // An area narrower than the box: it starts at the left margin.
        let narrow = Spot { node: spot(50., 100.).node, area: size(px(200.), px(600.)) };
        assert_eq!(placement(&narrow, px(340.), px(150.), px(8.)).1, px(-42.));
    }

    #[test]
    fn a_node_grows_a_little_and_at_least_to_full_size() {
        assert_eq!(grown(2.), 2.24);
        assert_eq!(grown(1.), 1.12);
        assert_eq!(grown(0.5), 1., "a picture fitted small: the node still reads");
    }

    #[test]
    fn a_box_that_closes_keeps_its_words_and_an_empty_one_keeps_nothing() {
        assert_eq!(kept("module:a", "  \n ", Some("refused".into())), None);
        assert_eq!(
            kept("module:a", "check the clock", None),
            Some(Unsent { key: "module:a".into(), text: "check the clock".into(), error: None })
        );
    }

    #[test]
    fn a_field_asks_about_what_the_picture_shows_and_not_about_an_id() {
        use super::{ContextChip, asks_about};
        let chip = ContextChip::item("root/sensor".into(), "Sensor".into(), "src/adc.c adc_start#1".into());
        assert_eq!(asks_about(&chip), "Ask about src/adc.c adc_start#1 in Sensor");
        let titled = ContextChip { title: Some("adc_start".into()), ..chip };
        assert_eq!(asks_about(&titled), "Ask about adc_start in Sensor");
        assert_eq!(asks_about(&ContextChip::module("root/sensor".into(), "Sensor".into())), "Ask about Sensor");
    }

    #[test]
    fn words_about_one_design_wait_for_it_while_another_is_open() {
        use super::State;
        use std::path::Path;
        let (board, harness) = (Path::new("board.system.json"), Path::new("harness.system.json"));
        // Every design has a root, so both chips have the same key.
        let words = |text: &str| Unsent { key: "module:root".into(), text: text.into(), error: None };
        let mut state = State::default();
        state.turn_to(board);
        keep(&mut state.unsent, words("where is the clock"));
        state.turn_to(harness);
        assert_eq!(take(&mut state.unsent, "module:root"), None, "nothing was written about this one");
        keep(&mut state.unsent, words("which wire is ground"));
        state.turn_to(board);
        assert_eq!(state.unsent, [words("where is the clock")]);
        state.turn_to(harness);
        assert_eq!(state.unsent, [words("which wire is ground")]);
    }

    #[test]
    fn a_message_that_fails_after_another_design_opened_waits_in_its_own() {
        use super::{State, give_back};
        use std::path::Path;
        let (board, harness) = (Path::new("board.system.json"), Path::new("harness.system.json"));
        let words = |text: &str| Unsent { key: "module:root".into(), text: text.into(), error: None };
        let mut state = State::default();
        state.turn_to(board);
        assert!(state.waiting_in(Some(board)).is_none() && state.waiting_in(None).is_none(), "it is open");
        keep(&mut state.unsent, words("and the reset"));
        state.turn_to(harness);
        keep(&mut state.unsent, words("which wire is ground"));
        if let Some(waiting) = state.waiting_in(Some(board)) {
            give_back(waiting, "module:root", "where is the clock", "No agent".into());
        }
        assert_eq!(state.unsent, [words("which wire is ground")], "the open one keeps its own words");
        state.turn_to(board);
        let back = Unsent { error: Some("No agent".into()), ..words("where is the clock\nand the reset") };
        assert_eq!(state.unsent, [back]);
    }

    #[test]
    fn words_that_wait_are_not_lost_to_those_of_another_window() {
        let words = |text: &str| Unsent { key: "module:a".to_owned(), text: text.to_owned(), error: None };
        let mut all = Vec::new();
        keep_with(&mut all, words("where is the clock"));
        keep_with(&mut all, words("where is the clock"));
        assert_eq!(all, [words("where is the clock")], "both windows had the same words");
        keep_with(&mut all, words("which wire is ground"));
        assert_eq!(all, [words("where is the clock\nwhich wire is ground")]);
        give_back(&mut all, "module:a", "how fast is it", "no agent".into());
        let all: Vec<_> = all.iter().map(|unsent| unsent.text.as_str()).collect();
        assert_eq!(all, ["how fast is it\nwhere is the clock\nwhich wire is ground"]);
    }

    #[test]
    fn kept_words_are_per_node_and_bounded() {
        let words = |key: &str, text: &str| Unsent { key: key.into(), text: text.into(), error: None };
        let mut all = Vec::new();
        keep(&mut all, words("module:a", "first"));
        keep(&mut all, words("module:b", "other"));
        keep(&mut all, words("module:a", "second"));
        assert_eq!(all.len(), 2, "newer words of a node replace its older ones");
        assert_eq!(take(&mut all, "module:a"), Some(words("module:a", "second")));
        assert_eq!(take(&mut all, "module:a"), None, "taken once");
        for number in 0..MAX_UNSENT + 3 {
            keep(&mut all, words(&format!("module:{number}"), "text"));
        }
        assert_eq!(all.len(), MAX_UNSENT);
        assert_eq!(take(&mut all, "module:b"), None, "the oldest went first");
    }

    #[test]
    fn opening_starts_at_rest_and_ends_grown() {
        let length = Duration::from_millis(140);
        assert_eq!(eased(Duration::ZERO, length), 0.);
        assert_eq!(eased(length, length), 1.);
        assert_eq!(eased(length * 3, length), 1.);
        assert!(eased(length / 2, length) > 0.5, "most of the move comes early");
    }
}
