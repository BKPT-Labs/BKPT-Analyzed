// SPDX-License-Identifier: GPL-3.0-or-later

//! The System Graph page shares selection and agent activity with the Zed Agent Panel.

use super::{SystemGraphView, inside};
use crate::agent_bridge::{self, ChatHandle, RowBody, StartAgent, StartRequest, ToolMark, TranscriptRow};
use acp_thread::{AcpThreadEvent, ThreadStatus};
use agent_settings::AgentProfileId;
use bkpt_debug_ui::{AgentCard, AgentCardState, running_border};
use bkpt_system_graph::journal;
use gpui::{prelude::*, *};
#[cfg(feature = "automation")]
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet, VecDeque},
    rc::Rc,
    time::{Duration, Instant},
};
use util::ResultExt as _;
use va_gpui_kit::theme::{Palette, alpha, current_palette};
use workspace::Workspace;

/// Chats kept in the session, open and archived.
const MAX_CHATS: usize = 64;
/// Transcript rows kept per chat; older entries stay in the full conversation.
const MAX_ROWS: usize = 2000;
const MAX_TOUCHES: usize = 64;
const MAX_READS: usize = 64;
/// Selected items one message names; the rest are counted.
const MAX_NAMED: usize = 12;
const MAX_SHAPES: usize = 4096;
/// How long a touched module keeps the moving border while its chat runs.
const TOUCH_WINDOW: Duration = Duration::from_secs(6);
const FRAME: Duration = Duration::from_millis(33);
const CHAT_PROFILE: &str = "bkpt";
const TITLE: &str = "System Graph chat";

/// What a context chip is about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Subject {
    /// The open layer, when nothing is picked.
    Layer { instance: String },
    Module { instance: String },
    /// Two modules, and the wire or net between them when one was picked.
    Pair { instance: String, peer: String, via: Option<String> },
    Contact { instance: String, contact: String },
    /// A file, test point or part shown in a module's map.
    Item { instance: String, item: String },
}

impl Subject {
    fn specificity(&self) -> u8 {
        match self {
            Self::Layer { .. } => 0,
            Self::Module { .. } => 1,
            Self::Pair { .. } => 2,
            Self::Contact { .. } | Self::Item { .. } => 3,
        }
    }

    fn instance(&self) -> &str {
        match self {
            Self::Layer { instance }
            | Self::Module { instance }
            | Self::Pair { instance, .. }
            | Self::Contact { instance, .. }
            | Self::Item { instance, .. } => instance,
        }
    }

}

/// One piece of the selection that goes with the next message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ContextChip {
    pub(crate) key: String,
    pub(crate) label: SharedString,
    /// The module's name, for pointer lines.
    pub(crate) name: String,
    /// What the picture calls something inside the module. The label says it
    /// as an agent looks it up.
    pub(crate) title: Option<SharedString>,
    pub(crate) subject: Subject,
}

impl ContextChip {
    pub(crate) fn layer(instance: String, name: String) -> Self {
        Self {
            key: format!("layer:{instance}"),
            label: format!("{name} (open layer)").into(),
            name,
            title: None,
            subject: Subject::Layer { instance },
        }
    }

    pub(crate) fn module(instance: String, name: String) -> Self {
        Self {
            key: format!("module:{instance}"),
            label: name.clone().into(),
            name,
            title: None,
            subject: Subject::Module { instance },
        }
    }

    pub(crate) fn pair(first: (String, String), second: (String, String), via: Option<String>) -> Self {
        let label = match &via {
            Some(via) => format!("{} and {} ({via})", first.1, second.1),
            None => format!("{} and {}", first.1, second.1),
        };
        Self {
            key: format!("pair:{}:{}:{}", first.0, second.0, via.as_deref().unwrap_or_default()),
            label: label.into(),
            name: format!("{} + {} link", first.1, second.1),
            title: None,
            subject: Subject::Pair { instance: first.0, peer: second.0, via },
        }
    }

    pub(crate) fn contact(instance: String, name: String, contact: String) -> Self {
        Self {
            key: format!("contact:{instance}:{contact}"),
            label: format!("{name} {contact}").into(),
            name,
            title: None,
            subject: Subject::Contact { instance, contact },
        }
    }

    pub(crate) fn item(instance: String, name: String, item: String) -> Self {
        Self {
            key: format!("item:{instance}:{item}"),
            label: format!("{item} in {name}").into(),
            name,
            title: None,
            subject: Subject::Item { instance, item },
        }
    }
}

/// One `context` query a message needs.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct ContextRequest {
    pub(crate) instance: String,
    pub(crate) peer: Option<String>,
    pub(crate) contact: Option<String>,
}

/// The queries for `chips`, most specific first, each once with the labels
/// of the chips it serves.
pub(crate) fn requests(chips: &[ContextChip]) -> Vec<(ContextRequest, Vec<SharedString>)> {
    let mut ordered: Vec<&ContextChip> = chips.iter().collect();
    ordered.sort_by_key(|chip| std::cmp::Reverse(chip.subject.specificity()));
    let mut requests: Vec<(ContextRequest, Vec<SharedString>)> = Vec::new();
    for chip in ordered {
        let request = match &chip.subject {
            Subject::Layer { instance } | Subject::Module { instance } | Subject::Item { instance, .. } => {
                ContextRequest { instance: instance.clone(), peer: None, contact: None }
            }
            Subject::Pair { instance, peer, .. } => {
                ContextRequest { instance: instance.clone(), peer: Some(peer.clone()), contact: None }
            }
            Subject::Contact { instance, contact } => {
                ContextRequest { instance: instance.clone(), peer: None, contact: Some(contact.clone()) }
            }
        };
        match requests.iter_mut().find(|(asked, _)| *asked == request) {
            Some((_, labels)) => labels.push(chip.label.clone()),
            None => requests.push((request, vec![chip.label.clone()])),
        }
    }
    requests
}

/// The single module the agent's queries default to after a message: the
/// one of the most specific chip.
pub(crate) fn anchor_of(chips: &[ContextChip]) -> Option<String> {
    chips
        .iter()
        .max_by_key(|chip| chip.subject.specificity())
        .map(|chip| chip.subject.instance().to_owned())
}

/// The modules a set of chips names, each with the module at the other end
/// when the chip is a wire between two. The open layer is the frame of the
/// picture, not a module in it.
fn named_modules(chips: &[ContextChip]) -> Vec<(String, Option<String>)> {
    chips
        .iter()
        .filter_map(|chip| match &chip.subject {
            Subject::Layer { .. } => None,
            Subject::Pair { instance, peer, .. } => Some((instance.clone(), Some(peer.clone()))),
            Subject::Module { instance } | Subject::Contact { instance, .. } | Subject::Item { instance, .. } => {
                Some((instance.clone(), None))
            }
        })
        .collect()
}

/// The modules a chat is about while it works: the ones its last message
/// named, else the ones it was started on. A reply seldom names its module
/// again, and the engineer still looks for the thread where it began.
pub(crate) fn chat_scope(last: &[ContextChip], first: &[ContextChip]) -> Vec<(String, Option<String>)> {
    let named = named_modules(last);
    if named.is_empty() { named_modules(first) } else { named }
}

/// What the moving border is for while a chat about `chips` works: a card
/// inside a module in place of its module. `called` finds the card by its
/// module and what the chat calls it.
fn working_on(
    chips: &[ContextChip],
    first: &[ContextChip],
    called: impl Fn(&str, &str) -> Option<String>,
) -> Vec<(String, Option<String>)> {
    let about = if named_modules(chips).is_empty() { first } else { chips };
    let mut scope = chat_scope(chips, first);
    for chip in about {
        if let Subject::Item { instance, item } = &chip.subject
            && let Some(card) = called(instance, item)
            && let Some(named) = scope.iter_mut().find(|(module, peer)| module == instance && peer.is_none())
        {
            named.0 = card;
        }
    }
    scope
}

/// How the selection line of a message begins. The agent's skill and tool
/// description name it, and the transcript finds the line by it.
pub(crate) const SELECTION_OPENING: &str = "Selected in System Graph: ";

/// How the context block of a message from an earlier Studio begins. A
/// saved thread still holds such blocks, and the transcript leaves them out.
const EARLIER_OPENING: &str = "This is the current bkpt_system context for ";

/// One line naming the selection, each item with the arguments `context`
/// takes for it, most specific first. Nothing else about the selection is
/// sent: the agent asks `bkpt_system` when a question needs it.
pub(crate) fn selection_line(chips: &[ContextChip]) -> Option<String> {
    let requests = requests(chips);
    if requests.is_empty() {
        return None;
    }
    let more = requests.len().saturating_sub(MAX_NAMED);
    let mut named: Vec<String> = requests
        .into_iter()
        .take(MAX_NAMED)
        .map(|(request, labels)| {
            // Quoted as Rust strings, so a name with a quote or a line break stays one argument on one line.
            let mut arguments = format!("instance {:?}", request.instance);
            if let Some(peer) = &request.peer {
                arguments.push_str(&format!(", peer {peer:?}"));
            }
            if let Some(contact) = &request.contact {
                arguments.push_str(&format!(", contact {contact:?}"));
            }
            let labels: Vec<&str> = labels.iter().map(AsRef::as_ref).collect();
            let labels: String =
                labels.join(", ").chars().map(|character| if character.is_control() { ' ' } else { character }).collect();
            format!("{labels} ({arguments})")
        })
        .collect();
    if more > 0 {
        named.push(format!("and {more} more"));
    }
    Some(format!("{SELECTION_OPENING}{}.", named.join("; ")))
}

/// The message as blocks: the engineer's words, then the selection line.
/// `named` leaves the line out, because the chat's thread already holds one
/// for the same chips.
pub(crate) fn compose(text: &str, chips: &[ContextChip], named: bool) -> Vec<String> {
    let mut blocks = vec![text.trim().to_owned()];
    if !named && let Some(line) = selection_line(chips) {
        blocks.push(format!("\n\n{line}"));
    }
    blocks
}

/// How many rows leave the front when the first entry shown moves from
/// `old` to `new`.
pub(crate) fn front_trim(old: usize, new: usize, rows: usize) -> usize {
    new.saturating_sub(old).min(rows)
}

/// The engineer's words of a user message and what Studio attached after
/// them, if it carries a selection line or an earlier context block.
pub(crate) fn split_attached(text: &str) -> (&str, Option<&str>) {
    let start = [SELECTION_OPENING, EARLIER_OPENING, journal::EDIT_MODE_OPENING, journal::EDITS_OPENING]
        .into_iter()
        .filter_map(|opening| text.find(opening))
        .min();
    match start {
        Some(start) => {
            let (words, attached) = text.split_at(start);
            (words.trim_end(), Some(attached))
        }
        None => (text, None),
    }
}

/// A `bkpt_system` call or link proposal of a conversation, as the host saw it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct AgentTouch {
    pub(crate) conversation: String,
    pub(crate) instance: Option<String>,
    pub(crate) peer: Option<String>,
    pub(crate) contact: Option<String>,
    pub(crate) operation: String,
    pub(crate) at: Instant,
}

pub(crate) fn remember_touch(ring: &mut VecDeque<AgentTouch>, touch: AgentTouch) {
    ring.push_back(touch);
    while ring.len() > MAX_TOUCHES {
        ring.pop_front();
    }
}

/// The touches of `conversation` within `window` of `now`, newest first.
pub(crate) fn recent_touches<'a>(
    ring: &'a VecDeque<AgentTouch>,
    conversation: &'a str,
    now: Instant,
    window: Duration,
) -> impl Iterator<Item = &'a AgentTouch> + 'a {
    ring.iter()
        .rev()
        .filter(move |touch| touch.conversation == conversation && now.saturating_duration_since(touch.at) <= window)
}

/// What a badge in the activity strip needs to know of one open chat.
pub(crate) struct ChatSummary {
    pub(crate) key: String,
    /// The chips of its last sent message; none before the first.
    pub(crate) about: Vec<ContextChip>,
    pub(crate) title: SharedString,
    pub(crate) state: AgentCardState,
    pub(crate) current: bool,
    /// The name of a chat with nothing to name it by yet, such as an
    /// external agent's display name.
    pub(crate) label: Option<String>,
}

pub(crate) const MAX_BADGES: usize = 12;

/// A badge's name: what the chat's last message was about, two items at
/// most and "+N" for the rest.
pub(crate) fn badge_label(about: &[ContextChip]) -> String {
    let mut names: Vec<String> = Vec::new();
    for chip in about {
        let name = match &chip.subject {
            Subject::Contact { contact, .. } => format!("{} {contact}", chip.name),
            Subject::Item { item, .. } => item.clone(),
            _ => chip.name.clone(),
        };
        if !names.contains(&name) {
            names.push(name);
        }
    }
    match names.len() {
        0 => "New chat".to_owned(),
        1 | 2 => names.join(" + "),
        more => format!("{} +{}", names[..2].join(" + "), more - 2),
    }
}

/// The badges of external agent sessions, after the chats of this panel. A
/// closed one stays hidden until its session starts another BKPT call.
pub(crate) fn external_summaries<'a>(
    chats: &'a [crate::ExternalAgentChat],
    hidden: &'a HashMap<String, u64>,
) -> impl Iterator<Item = ChatSummary> + 'a {
    chats
        .iter()
        .filter(|chat| hidden.get(&chat.key).is_none_or(|calls| chat.calls_started > *calls))
        .map(|chat| ChatSummary {
            key: chat.key.clone(),
            about: Vec::new(),
            title: chat.title.clone().unwrap_or_else(|| chat.label.clone().into()),
            state: match chat.state {
                crate::ExternalAgentState::Idle => AgentCardState::Idle,
                crate::ExternalAgentState::Generating => AgentCardState::Generating,
                crate::ExternalAgentState::Waiting => AgentCardState::Waiting,
            },
            current: false,
            label: Some(chat.label.clone()),
        })
}

/// The badges of the open chats, newest last, at most `MAX_BADGES` with
/// the current chat always among them, and how many did not fit.
pub(crate) fn badges(chats: &[ChatSummary]) -> (Vec<AgentCard>, usize) {
    let mut shown: Vec<&ChatSummary> = chats.iter().rev().take(MAX_BADGES).collect();
    if let Some(current) = chats.iter().find(|chat| chat.current)
        && !shown.iter().any(|chat| chat.current)
    {
        shown.pop();
        shown.push(current);
    }
    shown.reverse();
    shown.sort_by_key(|chat| chats.iter().position(|other| std::ptr::eq(other, *chat)));
    let overflow = chats.len() - shown.len();
    let cards = shown
        .into_iter()
        .map(|chat| AgentCard {
            key: chat.key.clone().into(),
            module: match &chat.label {
                Some(label) if chat.about.is_empty() => label.clone().into(),
                _ => badge_label(&chat.about).into(),
            },
            title: chat.title.clone(),
            instance: anchor_of(&chat.about),
            state: chat.state,
            current: chat.current,
        })
        .collect();
    (cards, overflow)
}

/// Where the graph drew something, recorded while it painted, so the page
/// can mark it without drawing the graph again.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum ShapeKey {
    Module(String),
    Wire(String, String),
    File(String),
}

#[derive(Clone, Debug)]
pub(crate) enum ShapeKind {
    Rect { bounds: Bounds<Pixels>, radius: Pixels },
    Circle { center: Point<Pixels>, radius: Pixels },
    Path(Vec<Point<Pixels>>),
}

/// How far up a shape lies: what a layer draws, over what lies around it and
/// under the cards drawn out of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Level {
    Around,
    Layer,
    Raised,
}

struct Shape {
    key: ShapeKey,
    kind: ShapeKind,
    clip: Bounds<Pixels>,
    level: Level,
    /// How much is left of a fill, from 0 to 1.
    tint: f32,
}

#[derive(Default)]
pub(crate) struct Shapes {
    drawn: RefCell<Vec<Shape>>,
    /// What covers the shapes of the levels under it.
    covers: RefCell<Vec<(Level, Bounds<Pixels>)>>,
}

impl Shapes {
    pub(crate) fn clear(&self) {
        self.drawn.borrow_mut().clear();
        self.covers.borrow_mut().clear();
    }

    pub(crate) fn record(&self, key: ShapeKey, kind: ShapeKind, clip: Bounds<Pixels>) {
        self.record_at(Level::Layer, key, kind, clip);
    }

    pub(crate) fn record_at(&self, level: Level, key: ShapeKey, kind: ShapeKind, clip: Bounds<Pixels>) {
        self.record_tinted(level, key, kind, clip, 1.);
    }

    /// The same for a card that opens, whose fill gives way to its inside.
    pub(crate) fn record_tinted(&self, level: Level, key: ShapeKey, kind: ShapeKind, clip: Bounds<Pixels>, tint: f32) {
        let mut drawn = self.drawn.borrow_mut();
        if drawn.len() < MAX_SHAPES {
            drawn.push(Shape { key, kind, clip, level, tint });
        }
    }

    pub(crate) fn cover(&self, level: Level, bounds: Bounds<Pixels>) {
        self.covers.borrow_mut().push((level, bounds));
    }
}

/// The parts of `clip` that none of `covers` lies over.
fn uncovered(clip: Bounds<Pixels>, covers: impl Iterator<Item = Bounds<Pixels>>) -> Vec<Bounds<Pixels>> {
    covers.fold(vec![clip], |parts, cover| {
        let mut left = Vec::with_capacity(parts.len());
        for part in parts {
            let hole = part.intersect(&cover);
            if hole.is_empty() {
                left.push(part);
                continue;
            }
            let (from, to) = (part.origin, part.bottom_right());
            let (hole_from, hole_to) = (hole.origin, hole.bottom_right());
            left.extend(
                [
                    Bounds::from_corners(from, point(to.x, hole_from.y)),
                    Bounds::from_corners(point(from.x, hole_to.y), to),
                    Bounds::from_corners(point(from.x, hole_from.y), point(hole_from.x, hole_to.y)),
                    Bounds::from_corners(point(hole_to.x, hole_from.y), point(to.x, hole_to.y)),
                ]
                .into_iter()
                .filter(|part| !part.is_empty()),
            );
        }
        left
    })
}

/// The modules to mark while an agent works on `working`: each one itself
/// where the graph draws it, else the nearest module around it that is drawn.
fn marked_modules<'a>(
    working: &'a [String],
    parent: impl Fn(&'a str) -> Option<&'a str>,
    drawn: &HashSet<&str>,
) -> HashSet<&'a str> {
    let around = |module: &'a String| std::iter::successors(Some(module.as_str()), |module| parent(*module));
    working.iter().filter_map(|module| around(module).find(|module| drawn.contains(module))).collect()
}

/// An empty element over its parent that records the parent's place.
pub(crate) fn recorder(shapes: &Rc<Shapes>, key: ShapeKey, radius: Pixels) -> impl IntoElement + use<> {
    recorder_at(Level::Layer, shapes, key, radius, 1.)
}

/// The same for an element that lies at `level` and has `tint` of its fill
/// left. A raised one covers what is under it.
pub(crate) fn recorder_at(level: Level, shapes: &Rc<Shapes>, key: ShapeKey, radius: Pixels, tint: f32) -> impl IntoElement + use<> {
    let shapes = shapes.clone();
    canvas(
        move |bounds, window, _| {
            if level == Level::Raised {
                shapes.cover(level, bounds);
            }
            shapes.record_tinted(level, key, ShapeKind::Rect { bounds, radius }, window.content_mask().bounds, tint);
        },
        |_, _, _, _| {},
    )
    .absolute()
    .inset_0()
}

struct Chat {
    native_drafts: Option<VecDeque<PendingContext>>,
    number: usize,
    handle: Option<ChatHandle>,
    /// The thread is being created for a send.
    preparing: bool,
    rows: Rc<RefCell<Vec<TranscriptRow>>>,
    /// The first thread entry the rows show.
    first: usize,
    /// The chips each sent message carried, by its thread entry.
    sent_chips: Rc<RefCell<HashMap<usize, Rc<[ContextChip]>>>>,
    /// The chip keys of the selection line the chat's thread last received.
    /// `None` when no line is known to be in the thread.
    named: Option<Vec<String>>,
    /// The edit-mode line the chat's thread last received; `None` when
    /// none is known to be in the thread.
    edit_named: Option<String>,
    /// The journal number of the engineer's edits the thread was last told;
    /// `None` for a thread that was never told, or lost what it was told.
    told: Option<u64>,
    /// Counts sends; a cancel moves it on, so a send still preparing is
    /// dropped when it finishes.
    ticket: u64,
    /// The text of the message being prepared, returned to the input if
    /// it is cancelled or fails.
    pending_text: Option<String>,
    /// Text to put back into this chat's input when it is next drawn.
    restore: Option<String>,
    /// The folder the chat's thread works in. A design under another root
    /// gets a new thread.
    folder: Option<std::path::PathBuf>,
    /// The scope of the last message sent, used by the activity badge and tool queries.
    outline: Rc<[ContextChip]>,
    reads: VecDeque<String>,
    /// The files its agent wrote lately, with when it was last seen to.
    edits: VecDeque<(String, Instant)>,
    error: Option<SharedString>,
    /// Retired by the engineer: no badge, kept in the chats list.
    archived: bool,
    /// A node's chat box sends its one message from this chat. If that
    /// message does not reach the agent, it goes back to the box.
    asked: Option<Asked>,
    /// The design that node is of. Another one can be open by then.
    asked_of: Option<std::path::PathBuf>,
    _events: Option<Subscription>,
}

/// How a node's chat box came by the chat for its message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Asked {
    /// Made for it: it leaves again if the message does not go.
    Made,
    /// The engineer's empty chat: it stays, as it was.
    Took,
}

impl Chat {
    fn new(number: usize) -> Self {
        Self {
            native_drafts: None,
            number,
            handle: None,
            preparing: false,
            rows: Rc::default(),
            first: 0,
            sent_chips: Rc::default(),
            named: None,
            edit_named: None,
            told: None,
            ticket: 0,
            pending_text: None,
            restore: None,
            folder: None,
            outline: Rc::from([]),
            reads: VecDeque::new(),
            edits: VecDeque::new(),
            error: None,
            archived: false,
            asked: None,
            asked_of: None,
            _events: None,
        }
    }

    fn generating(&self, cx: &App) -> bool {
        self.handle.as_ref().is_some_and(|handle| handle.status(cx) != ThreadStatus::Idle)
    }

    fn state(&self, cx: &App) -> &'static str {
        if self.preparing {
            return "preparing";
        }
        let Some(handle) = &self.handle else {
            return "new";
        };
        let waiting = self.rows.borrow().iter().any(|row| matches!(&row.body, RowBody::Tool { permission: Some(_), .. }));
        match handle.status(cx) {
            ThreadStatus::Idle if handle.error(cx).is_some() => "error",
            ThreadStatus::Idle => "idle",
            _ if waiting => "waiting_for_permission",
            _ => "generating",
        }
    }

    fn badge_state(&self, cx: &App) -> AgentCardState {
        match self.state(cx) {
            "generating" | "preparing" => AgentCardState::Generating,
            "waiting_for_permission" => AgentCardState::Waiting,
            "error" => AgentCardState::Failed,
            "new" => AgentCardState::New,
            _ => AgentCardState::Idle,
        }
    }

    fn key(&self) -> String {
        self.number.to_string()
    }

    fn title(&self, cx: &App) -> SharedString {
        self.handle
            .as_ref()
            .and_then(|handle| handle.title(cx))
            .unwrap_or_else(|| format!("Chat {}", self.number).into())
    }

    fn counts(&self) -> agent_bridge::Counts {
        let rows = self.rows.borrow();
        agent_bridge::Counts::of(rows.iter().filter_map(|row| match &row.body {
            RowBody::Tool { facts, .. } => Some(facts),
            _ => None,
        }))
    }

    /// Rows for thread entries from `from` on, replacing what was there.
    fn sync(&mut self, from: usize, cx: &App) {
        let Some(handle) = &self.handle else {
            return;
        };
        let thread = handle.thread.read(cx);
        let entries = thread.entries();
        let first = entries.len().saturating_sub(MAX_ROWS);
        let mut rows = self.rows.borrow_mut();
        // Over the bound, rows leave from the front and the rest stay.
        if first > self.first && from >= self.first {
            let dropped = front_trim(self.first, first, rows.len());
            rows.drain(..dropped);
            self.first = first;
        }
        if first != self.first || from < self.first {
            self.first = first;
            *rows = entries
                .iter()
                .enumerate()
                .skip(first)
                .map(|(index, entry)| agent_bridge::row(index, entry, thread, cx))
                .collect();
        } else {
            let start = from.max(first) - first;
            let old = rows.len();
            rows.truncate(start.min(old));
            let kept = rows.len();
            rows.extend(
                entries
                    .iter()
                    .enumerate()
                    .skip(first + kept)
                    .map(|(index, entry)| agent_bridge::row(index, entry, thread, cx)),
            );
        }
        self.sent_chips.borrow_mut().retain(|index, _| *index >= first && *index < entries.len());
        for row in rows.iter().skip(from.saturating_sub(first)) {
            remember_files(row, &mut self.reads, &mut self.edits);
        }
    }

    /// One entry changed: only its row is projected again.
    fn update_row(&mut self, index: usize, cx: &App) {
        let Some(handle) = &self.handle else {
            return;
        };
        let thread = handle.thread.read(cx);
        let Some(entry) = thread.entries().get(index) else {
            return;
        };
        let Some(position) = index.checked_sub(self.first) else {
            return;
        };
        let row = agent_bridge::row(index, entry, thread, cx);
        remember_files(&row, &mut self.reads, &mut self.edits);
        let mut rows = self.rows.borrow_mut();
        if let Some(slot) = rows.get_mut(position) {
            *slot = row;
        }
    }
}

/// Keeps the file a tool call reads or writes. A finished edit says nothing
/// new unless it was seen going on: an old thread is read whole.
fn remember_files(row: &TranscriptRow, reads: &mut VecDeque<String>, edits: &mut VecDeque<(String, Instant)>) {
    let RowBody::Tool { facts, mark, .. } = &row.body else {
        return;
    };
    if let Some(read) = facts.read.as_ref().filter(|read| !reads.contains(read)) {
        reads.push_back(read.clone());
        while reads.len() > MAX_READS {
            reads.pop_front();
        }
    }
    if let Some(edit) = &facts.edit {
        let known = edits.iter().position(|(path, _)| path == edit);
        let going = matches!(mark, ToolMark::Pending | ToolMark::Running | ToolMark::Waiting);
        if known.is_some() || going {
            known.and_then(|known| edits.remove(known));
            edits.push_back((edit.clone(), Instant::now()));
            while edits.len() > MAX_READS {
                edits.pop_front();
            }
        }
    }
}

pub struct ChatPanel {
    graph: Entity<SystemGraphView>,
    debuggers: crate::bench_runtime::Debuggers,
    chats: Vec<Chat>,
    current: usize,
    next_number: usize,
    touches: VecDeque<AgentTouch>,
    animation: Option<Task<()>>,
    /// `animation` is the frames of a moving border, not a wait for the marks to run out.
    frames: bool,
    epoch: Instant,
    shown_cards: (Vec<AgentCard>, usize),
    /// The debuggers that have the current badges.
    pushed: HashSet<EntityId>,
    /// Threads of chats that left the list, removed from Zed's list when
    /// nothing was sent in them.
    discards: Vec<ChatHandle>,
    error: Option<SharedString>,
    /// External agent sessions that used the BKPT tools, as the bridge
    /// reported them.
    external: Vec<crate::ExternalAgentChat>,
    /// External badges the engineer closed, with the session's call count
    /// then; each returns with its session's next BKPT call.
    hidden_external: HashMap<String, u64>,

}

/// The draft after a send failed: the failed message first, then what the
/// engineer typed meanwhile, so neither is lost.
fn restored(failed: &str, typed: &str) -> String {
    match (failed.trim().is_empty(), typed.trim().is_empty()) {
        (_, true) => failed.to_owned(),
        (true, false) => typed.to_owned(),
        (false, false) => format!("{failed} {typed}"),
    }
}

struct PendingContext {
    fingerprint: [u8; 32],
    design: Option<String>,
    chips: Rc<[ContextChip]>,
    /// The draft carries a selection line.
    selection: bool,
    edit: EditLines,
}

/// The edit-mode and edits lines one message carries, and what its thread
/// holds once it went.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct EditLines {
    pub(crate) lines: Vec<String>,
    /// The edit-mode line among `lines`, if it goes.
    pub(crate) edit_mode: Option<String>,
    /// The journal number the thread is told up to.
    pub(crate) told: u64,
}

/// What a thread was told of the engineer's edits once a message reached
/// it. Only an edit line starts the count: a thread never told edit mode
/// was on gets no edits line, so a selection line alone tells it nothing.
pub(crate) fn told_after(told: Option<u64>, edit: &EditLines) -> Option<u64> {
    match told {
        Some(told) => Some(told.max(edit.told)),
        None => (!edit.lines.is_empty()).then_some(edit.told),
    }
}

fn fingerprint(text: &str) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    Sha256::digest(text.trim().as_bytes()).into()
}

pub(super) fn ai_disabled(cx: &App) -> bool {
    use settings::Settings as _;
    project::DisableAiSettings::get_global(cx).disable_ai
}

fn visible_graph(workspace: &WeakEntity<Workspace>, cx: &App) -> Option<Entity<SystemGraphView>> {
    let host = cx
        .try_global::<crate::Hosts>()?
        .0
        .get(&workspace.entity_id())?
        .upgrade()?;
    let host = host.read(cx);
    if ai_disabled(cx)
        || !host
            .debugger
            .read(cx)
            .panel_is_active(bkpt_debug_ui::PanelKind::CapabilityGraph)
    {
        return None;
    }
    host.owners.system_graph.get().cloned()
}

pub(crate) fn composer_selection(
    workspace: &WeakEntity<Workspace>,
    cx: &App,
) -> Option<agent_ui::graph_context::GraphSelection> {
    let graph = visible_graph(workspace, cx)?;
    let graph = graph.read(cx);
    let editing = graph.edit_mode();
    if (graph.selection.is_empty() && !editing) || graph.assembly.is_none() {
        return None;
    }
    let folder = graph.design_root(cx).or_else(|| graph.project_folder(cx))?;
    let project = graph.project.read(cx);
    if !project.is_local()
        || !project
            .visible_worktrees(cx)
            .any(|tree| tree.read(cx).abs_path().as_ref() == folder)
        || project::trusted_worktrees::TrustedWorktrees::try_get_global(cx).is_none()
        || project::trusted_worktrees::TrustedWorktrees::has_restricted_worktrees(
            &project.worktree_store(),
            cx,
        )
    {
        return None;
    }
    Some(agent_ui::graph_context::GraphSelection {
        folder,
        revision: graph.selection_revision,
        deferred: false,
        editing,
        chips: graph
            .selection
            .iter()
            .map(|chip| (chip.key.clone().into(), chip.label.clone()))
            .collect(),
    })
}

pub(super) fn chat_page(graph: &SystemGraphView, cx: &App) -> Option<Entity<ChatPanel>> {
    crate::owners_for_project(graph.project.entity_id(), cx)
        .ok()
        .and_then(|owners| owners.chat_panel.get().cloned())
}

pub(crate) fn composer_context(
    workspace: &WeakEntity<Workspace>,
    thread_id: agent_ui::ThreadId,
    selection: &agent_ui::graph_context::GraphSelection,
    cx: &mut App,
) -> Task<anyhow::Result<String>> {
    let Some(graph) = visible_graph(workspace, cx) else {
        return Task::ready(Ok(String::new()));
    };
    let Some(window_workspace) = workspace.upgrade() else {
        return Task::ready(Err(anyhow::anyhow!("The workspace closed.")));
    };
    let view = graph.read(cx);
    if view.selection_revision != selection.revision {
        return Task::ready(Err(anyhow::anyhow!(
            "The graph selection changed. Review the context in your draft."
        )));
    }
    let chips: Rc<[ContextChip]> = view
        .selection
        .iter()
        .filter(|chip| selection.chips.iter().any(|(key, _)| key.as_ref() == chip.key))
        .cloned()
        .collect();
    let Some(folder) = view.design_root(cx).or_else(|| view.project_folder(cx)) else {
        return Task::ready(Err(anyhow::anyhow!(
            "Open the graph's project folder to share its selection."
        )));
    };
    // Chips name occurrences of the picture; the edit lines do not.
    if !chips.is_empty() && !view.projection_settled() {
        return Task::ready(Err(anyhow::anyhow!("Studio is refreshing the graph. Send again when it finishes.")));
    }
    let design = view.design_identity().map(|(_, digest)| digest);
    let keys: Vec<String> = chips.iter().map(|chip| chip.key.clone()).collect();
    // A draft that waits behind another turn can go out after a compaction took the line away.
    let deferred = selection.deferred;
    let editing = selection.editing;
    if let Some(refusal) = agent_bridge::trust_refusal(&window_workspace, &folder, cx) {
        return Task::ready(Err(anyhow::anyhow!(refusal.message())));
    }
    // Deferred: the chat page reads the thread's views, and the composer
    // is still updating its own while it asks.
    cx.spawn(async move |cx| {
        cx.update(|cx| {
            let page = chat_page(graph.read(cx), cx);
            let named = !deferred && page.as_ref().is_some_and(|page| page.read(cx).names(&thread_id, &keys, cx));
            let selection_line = compose("", &chips, named).concat();
            let Some(page) = page else {
                return Ok(selection_line);
            };
            page.update(cx, |page, cx| {
                // A thread becomes one of the page's chats only when this
                // message carries something to track; one it does not know
                // yet gets the lines of a new thread.
                let known = page.chat_of(&thread_id);
                let edit = match known {
                    Some(position) => page.edit_lines(position, deferred, cx),
                    None if editing => page
                        .thread_handle(&window_workspace, thread_id, cx)
                        .map(|handle| page.lines_for(&handle, None, None, handle.status(cx) != ThreadStatus::Idle, deferred, cx))
                        .unwrap_or_default(),
                    None => EditLines::default(),
                };
                let context = format!(
                    "{selection_line}{}",
                    edit.lines.iter().map(|line| format!("\n\n{line}")).collect::<String>()
                );
                if !context.is_empty()
                    && let Some(position) = known.or_else(|| page.chat_for_thread(&window_workspace, thread_id, cx))
                {
                    page.track_draft(position, chips.clone(), !selection_line.is_empty(), edit, &context, design);
                }
                // A message with no chips leaves the selection its thread last named.
                if selection_line.is_empty() && !chips.is_empty() {
                    page.keep_anchor(&thread_id, &chips, cx);
                }
                Ok(context)
            })
        })
    })
}

impl ChatPanel {
    fn chat_of(&self, thread_id: &agent_ui::ThreadId) -> Option<usize> {
        self.chats
            .iter()
            .position(|chat| chat.handle.as_ref().is_some_and(|handle| &handle.thread_id == thread_id))
    }

    /// The page's chat for a thread of the agent panel, made for it when it
    /// has none. Reads the thread's views, so not for the composer while it
    /// updates them.
    fn chat_for_thread(&mut self, workspace: &Entity<Workspace>, thread_id: agent_ui::ThreadId, cx: &mut Context<Self>) -> Option<usize> {
        if let Some(index) = self.chat_of(&thread_id) {
            return Some(index);
        }
        let handle = self.thread_handle(workspace, thread_id, cx)?;
        let index = self.available_chat()?;
        let chat = self.chats.get_mut(index)?;
        let number = chat.number;
        chat._events = Some(agent_bridge::subscribe(
            &handle,
            cx,
            move |this: &mut Self, event, cx| this.thread_event(number, event, cx),
        ));
        chat.handle = Some(handle);
        chat.sync(0, cx);
        Some(index)
    }

    /// A handle on a thread of the agent panel, without making it a chat.
    fn thread_handle(&self, workspace: &Entity<Workspace>, thread_id: agent_ui::ThreadId, cx: &mut Context<Self>) -> Option<ChatHandle> {
        let panel = workspace.read(cx).panel::<agent_ui::AgentPanel>(cx)?;
        let view = panel.read(cx).conversation_view_for_id(&thread_id, cx).cloned()?;
        agent_bridge::handle_for(view, thread_id, workspace.downgrade(), None, cx).ok()
    }

    fn track_draft(&mut self, index: usize, chips: Rc<[ContextChip]>, selection: bool, edit: EditLines, text: &str, design: Option<String>) {
        let Some(chat) = self.chats.get_mut(index) else {
            return;
        };
        let pending = chat.native_drafts.get_or_insert_with(VecDeque::new);
        if pending.len() >= MAX_TOUCHES {
            pending.pop_front();
        }
        pending.push_back(PendingContext {
            fingerprint: fingerprint(text),
            design,
            chips,
            selection,
            edit,
        });
    }

    /// The edit-mode line and the engineer's edits line the next message of
    /// chat `position` carries. The edit-mode line goes when it changed for
    /// the thread; the thread is not trusted to hold one while a turn runs,
    /// for a message that waits behind another turn, or for an external
    /// agent whose history Studio cannot follow. The edits line names what
    /// happened since the thread was last told.
    fn edit_lines(&self, position: usize, deferred: bool, cx: &App) -> EditLines {
        let Some(chat) = self.chats.get(position) else {
            return EditLines::default();
        };
        let Some(handle) = &chat.handle else {
            return EditLines::default();
        };
        // A draft that already carries the edits up to some number, and has
        // not reached the thread yet, is not told them again by the next one.
        let pending = chat.native_drafts.iter().flatten().filter(|draft| !draft.edit.lines.is_empty()).map(|draft| draft.edit.told).max();
        let told = match (chat.told, pending) {
            (Some(told), Some(pending)) => Some(told.max(pending)),
            (told, pending) => told.or(pending),
        };
        self.lines_for(handle, chat.edit_named.as_deref(), told, chat.generating(cx), deferred, cx)
    }

    /// The lines for a thread that is known to hold the edit-mode line
    /// `held` and was told the edits up to `told`.
    fn lines_for(&self, handle: &ChatHandle, held: Option<&str>, told: Option<u64>, generating: bool, deferred: bool, cx: &App) -> EditLines {
        let graph = self.graph.read(cx);
        let trusted = !deferred && !generating && handle.native(cx);
        let held = held.filter(|_| trusted);
        let facts = graph.edit_mode_facts(cx);
        let edit_mode = journal::edit_mode_to_send(facts.as_ref(), &handle.conversation, held);
        let edits = graph.edit.journal.line(told);
        EditLines {
            lines: edit_mode.iter().chain(edits.iter()).cloned().collect(),
            edit_mode,
            told: graph.edit.journal.last(),
        }
    }

    /// What the thread of `conversation` is known to hold: its edit-mode
    /// line and the journal number it was told up to.
    #[cfg(feature = "automation")]
    pub(crate) fn told_state(&self, conversation: &str) -> Option<(Option<String>, Option<u64>)> {
        self.chats
            .iter()
            .find(|chat| chat.handle.as_ref().is_some_and(|handle| handle.conversation == conversation))
            .map(|chat| (chat.edit_named.clone(), chat.told))
    }

    /// Whether the thread of `thread_id` already holds a selection line for
    /// the chips of `keys`. Not while a turn runs: a draft queued behind it
    /// can go out after entries left the thread. Nor for an external agent,
    /// which keeps a history Studio cannot follow.
    fn names(&self, thread_id: &agent_ui::ThreadId, keys: &[String], cx: &App) -> bool {
        self.chats
            .iter()
            .find(|chat| chat.handle.as_ref().is_some_and(|handle| &handle.thread_id == thread_id))
            .is_some_and(|chat| {
                chat.named.as_deref() == Some(keys)
                    && !chat.generating(cx)
                    && chat.handle.as_ref().is_some_and(|handle| handle.native(cx))
            })
    }

    /// A message that carries no line still says what the agent's queries
    /// default to. The design file can have changed since the line went.
    fn keep_anchor(&mut self, thread_id: &agent_ui::ThreadId, chips: &[ContextChip], cx: &mut Context<Self>) {
        let Some(position) = self
            .chats
            .iter()
            .position(|chat| chat.handle.as_ref().is_some_and(|handle| &handle.thread_id == thread_id))
        else {
            return;
        };
        let chat = &mut self.chats[position];
        let Some(conversation) = chat.handle.as_ref().map(|handle| handle.conversation.clone()) else {
            return;
        };
        chat.archived = false;
        self.current = position;
        let anchor = anchor_of(chips);
        self.graph.update(cx, |graph, _| graph.remember_chat_anchor(&conversation, anchor));
        self.push_cards(cx);
        cx.notify();
    }

    pub(crate) fn new(
        graph: Entity<SystemGraphView>,
        debuggers: crate::bench_runtime::Debuggers,
    ) -> Self {
        Self {
            graph,
            debuggers,
            chats: vec![Chat::new(1)],
            current: 0,
            next_number: 2,
            touches: VecDeque::new(),
            animation: None,
            frames: false,
            epoch: Instant::now(),
            shown_cards: (Vec::new(), 0),
            pushed: HashSet::new(),
            discards: Vec::new(),
            error: None,
            external: Vec::new(),
            hidden_external: HashMap::new(),
        }
    }

    fn current_chat(&self) -> Option<&Chat> {
        self.chats.get(self.current)
    }

    fn position_by_number(&self, number: usize) -> Option<usize> {
        self.chats.iter().position(|chat| chat.number == number)
    }

    fn available_chat(&mut self) -> Option<usize> {
        if self.current_chat().is_some_and(|chat| chat.handle.is_none() && !chat.preparing && !chat.archived) {
            return Some(self.current);
        }
        // The session keeps a bounded list: the oldest archived chat goes first.
        if self.chats.len() >= MAX_CHATS {
            let oldest = self.chats.iter().position(|chat| chat.archived)?;
            let mut evicted = self.chats.remove(oldest);
            evicted.ticket += 1;
            if evicted.native_drafts.is_none() {
                self.discards.extend(evicted.handle.take());
            }
            if oldest < self.current {
                self.current -= 1;
            }
        }
        self.chats.push(Chat::new(self.next_number));
        self.next_number += 1;
        Some(self.chats.len() - 1)
    }

    pub(crate) fn new_chat(&mut self, cx: &mut Context<Self>) {
        if let Some(position) = self.available_chat() {
            self.current = position;
        } else {
            self.error = Some("Archive a chat before starting another".into());
        }
        self.push_cards(cx);
        cx.notify();
    }

    fn position_of(&self, key: &str) -> Option<usize> {
        self.chats.iter().position(|chat| chat.key() == key)
    }

    /// Makes a chat current; an archived one becomes open again.
    pub(crate) fn open_chat(&mut self, position: usize, cx: &mut Context<Self>) -> Result<(), String> {
        let chat = self.chats.get_mut(position).ok_or("No such chat")?;
        chat.archived = false;
        self.current = position;
        self.push_cards(cx);
        cx.notify();
        Ok(())
    }

    /// A message still being prepared is dropped: nothing is sent when its
    /// thread is ready, its text goes back to its draft, and a thread made
    /// for it is removed again.
    fn cancel_preparing(&mut self, position: usize) -> bool {
        let Some(chat) = self.chats.get_mut(position) else {
            return false;
        };
        if !chat.preparing {
            return false;
        }
        chat.ticket += 1;
        chat.preparing = false;
        // Stopped by the engineer: from here on it is a chat like any other.
        chat.asked = None;
        if chat.handle.is_none() {
            chat.outline = Rc::from([]);
        }
        if let Some(text) = chat.pending_text.take() {
            chat.restore = Some(restored(&text, chat.restore.as_deref().unwrap_or_default()));
        }
        true
    }

    /// Retires a chat: its badge goes, a message still being prepared is
    /// dropped and a running turn stops. The Zed thread stays.
    pub(crate) fn archive_chat(&mut self, position: usize, cx: &mut Context<Self>) -> Result<(), String> {
        self.cancel_preparing(position);
        let chat = self.chats.get_mut(position).ok_or("No such chat")?;
        // A message handed to the thread can still report idle while it is
        // queued, so the turn is cancelled whatever the status says.
        if let Some(handle) = &chat.handle {
            agent_bridge::stop(handle, cx)?;
        }
        chat.archived = true;
        if position == self.current {
            match self.chats.iter().rposition(|chat| !chat.archived) {
                Some(open) => self.current = open,
                None => {
                    self.push_cards(cx);
                    self.new_chat(cx);
                    return Ok(());
                }
            }
        }
        self.push_cards(cx);
        cx.notify();
        Ok(())
    }

    pub(crate) fn archive_by_key(&mut self, key: &str, cx: &mut Context<Self>) -> Result<(), String> {
        // Closing an external badge hides it; the agent's thread is not touched.
        if let Some(chat) = self.external.iter().find(|chat| chat.key == key) {
            self.hidden_external.insert(chat.key.clone(), chat.calls_started);
            self.push_cards(cx);
            return Ok(());
        }
        let position = self.position_of(key).ok_or("No such chat")?;
        self.archive_chat(position, cx)
    }

    #[cfg(feature = "automation")]
    pub(crate) fn unarchive_chat(&mut self, position: usize, cx: &mut Context<Self>) -> Result<(), String> {
        let chat = self.chats.get_mut(position).ok_or("No such chat")?;
        chat.archived = false;
        self.push_cards(cx);
        cx.notify();
        Ok(())
    }

    /// A message from a node's chat box: a new chat about `chips`, with the
    /// agent a new thread of the Agent Panel would use. The panel is not
    /// shown; the chat's badge is.
    pub(crate) fn ask(
        &mut self,
        text: String,
        chips: Rc<[ContextChip]>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        // The same test `available_chat` makes before it adds a chat.
        let took = self.current_chat().is_some_and(|chat| chat.handle.is_none() && !chat.preparing && !chat.archived);
        let position = self.available_chat().ok_or("Archive a chat before starting another")?;
        let asked = if took { Asked::Took } else { Asked::Made };
        // Current also when the send is refused, so the next one takes this
        // empty chat again and no second one is made.
        self.current = position;
        let design = self.graph.read(cx).chat_design();
        let chat = self.chats.get_mut(position).ok_or("No such chat")?;
        chat.asked = Some(asked);
        chat.asked_of = design;
        let number = chat.number;
        let sent = self.send(number, text, chips, StartAgent::Selected, window, cx);
        if sent.is_err()
            && let Some(chat) = self.chats.get_mut(position)
        {
            chat.asked = None;
        }
        sent
    }

    /// Sends `text` from chat `number`, naming `chips` as the selection and
    /// creating its thread with `agent` first when this is its first
    /// message. The chips are those of this moment, so a selection changed
    /// later only affects the next message.
    pub(crate) fn send(
        &mut self,
        number: usize,
        text: String,
        chips: Rc<[ContextChip]>,
        agent: StartAgent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if ai_disabled(cx) {
            return Err("AI is turned off in the settings".into());
        }
        if text.trim().is_empty() {
            return Err("Type a message first".into());
        }
        let position = self.position_by_number(number).ok_or("No such chat")?;
        let chat = self.chats.get(position).ok_or("No such chat")?;
        if chat.preparing || chat.generating(cx) {
            return Err("Wait for the answer, or stop it, before sending again".into());
        }
        let held_folder = chat.handle.as_ref().and(chat.folder.clone());
        let graph = self.graph.read(cx);
        let keys: Vec<String> = chips.iter().map(|chip| chip.key.clone()).collect();
        let folder = graph.design_root(cx).or_else(|| graph.project_folder(cx));
        // A thread about to be created holds no selection line, and another
        // agent keeps a history Studio cannot follow.
        let named = held_folder.is_some()
            && held_folder == folder
            && chat.named.as_deref() == Some(keys.as_slice())
            && chat.handle.as_ref().is_some_and(|handle| handle.native(cx));
        let workspace =
            Workspace::for_window(window, cx).ok_or("Open System Graph in a workspace window to chat with the agent")?;
        let folder = folder.ok_or("Open a local project folder to chat with the agent")?;
        // Trust is checked on every send: it can be withdrawn mid-session.
        if let Some(refusal) = agent_bridge::trust_refusal(&workspace, &folder, cx) {
            return Err(refusal.message().to_owned());
        }
        let starting = if held_folder.as_ref() == Some(&folder) {
            None
        } else {
            let request = StartRequest {
                folder: Some(folder.clone()),
                title: Some(TITLE.into()),
                profile: Some(AgentProfileId(CHAT_PROFILE.into())),
                agent,
            };
            Some(agent_bridge::start(&workspace, request, window, cx)?)
        };
        self.error = None;
        let Some(chat) = self.chats.get_mut(position) else {
            return Err("No such chat".into());
        };
        chat.preparing = true;
        chat.error = None;
        chat.ticket += 1;
        chat.pending_text = Some(text);
        // The badge of a first message names its subject while its thread starts.
        if chat.handle.is_none() {
            chat.outline = chips.clone();
        }
        let ticket = chat.ticket;
        self.push_cards(cx);
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let started = match starting {
                Some(task) => Some(task.await),
                None => None,
            };
            this.update_in(cx, |this, window, cx| {
                this.finish_send(number, ticket, chips, named, (started, folder), window, cx)
            })
            .log_err();
        })
        .detach();
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_send(
        &mut self,
        number: usize,
        ticket: u64,
        chips: Rc<[ContextChip]>,
        named: bool,
        (started, folder): (Option<Result<ChatHandle, String>>, std::path::PathBuf),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let position = self.position_by_number(number);
        let current = position.and_then(|position| self.chats.get(position)).is_some_and(|chat| chat.ticket == ticket);
        let Some(position) = position.filter(|_| current) else {
            // Cancelled, archived or evicted while it was prepared.
            if let Some(Ok(handle)) = started {
                agent_bridge::discard(&handle, window, cx);
            }
            cx.notify();
            return;
        };
        let asked_about = chips.first().cloned();
        let failed = |this: &mut Self, error: String, window: &mut Window, cx: &mut Context<Self>| {
            let Some(chat) = this.chats.get_mut(position) else {
                return;
            };
            chat.preparing = false;
            if chat.handle.is_none() {
                chat.outline = Rc::from([]);
            }
            let text = chat.pending_text.take();
            match asked_about.clone().filter(|_| chat.asked.is_some()) {
                Some(chip) => this.return_ask(position, chip, text.as_deref().unwrap_or_default(), error, window, cx),
                None => {
                    chat.error = Some(error.into());
                    // The engineer's words come back to this chat's draft.
                    if let Some(text) = text {
                        chat.restore = Some(restored(&text, chat.restore.as_deref().unwrap_or_default()));
                    }
                }
            }
            this.push_cards(cx);
            cx.notify();
        };
        match started {
            Some(Ok(handle)) => {
                let events = agent_bridge::subscribe(&handle, cx, move |this: &mut Self, event, cx| {
                    this.thread_event(number, event, cx)
                });
                if let Some(chat) = self.chats.get_mut(position) {
                    // The thread of another folder stays in Zed's list.
                    chat.handle = Some(handle);
                    chat.named = None;
                    chat.edit_named = None;
                    chat.told = None;
                    chat.folder = Some(folder.clone());
                    chat._events = Some(events);
                    chat.first = usize::MAX;
                    chat.sync(0, cx);
                }
            }
            Some(Err(error)) => return failed(self, error, window, cx),
            None => {}
        }
        // Trust and AI can be turned off while the thread starts: both are
        // checked again right before the message goes.
        if ai_disabled(cx) {
            return failed(self, "AI is turned off in the settings".to_owned(), window, cx);
        }
        let Some(workspace) = Workspace::for_window(window, cx) else {
            return failed(self, "Open System Graph in a workspace window to chat with the agent".to_owned(), window, cx);
        };
        if let Some(refusal) = agent_bridge::trust_refusal(&workspace, &folder, cx) {
            return failed(self, refusal.message().to_owned(), window, cx);
        }
        let text = self.chats.get(position).and_then(|chat| chat.pending_text.clone()).unwrap_or_default();
        let mut blocks = compose(&text, &chips, named);
        let selection_sent = blocks.len() > 1;
        let edit = self.edit_lines(position, false, cx);
        blocks.extend(edit.lines.iter().map(|line| format!("\n\n{line}")));
        let Some(conversation) = self
            .chats
            .get(position)
            .and_then(|chat| chat.handle.as_ref())
            .map(|handle| handle.conversation.clone())
        else {
            return failed(self, agent_bridge::NOT_CONNECTED.to_owned(), window, cx);
        };
        // Registered before the turn starts, so the first query already
        // defaults to the module. A message with no chips sends no line, and
        // the selection its thread last named still holds.
        if let Some(anchor) = anchor_of(&chips) {
            self.graph.update(cx, |graph, _| graph.remember_chat_anchor(&conversation, Some(anchor)));
        }
        let Some(chat) = self.chats.get_mut(position) else {
            return;
        };
        let Some(handle) = &chat.handle else {
            return;
        };
        match agent_bridge::send(handle, &blocks, window, cx) {
            Ok(entry) => {
                chat.sent_chips.borrow_mut().insert(entry, chips.clone());
                if selection_sent {
                    chat.named = Some(chips.iter().map(|chip| chip.key.clone()).collect());
                }
                if let Some(told) = told_after(chat.told, &edit) {
                    chat.told = Some(told);
                }
                if let Some(line) = edit.edit_mode {
                    chat.edit_named = Some(line);
                }
                chat.outline = chips;
                chat.preparing = false;
                chat.pending_text = None;
                // From here on it is a chat like any other.
                chat.asked = None;
                self.push_cards(cx);
                cx.notify();
            }
            Err(error) => failed(self, error, window, cx),
        }
    }

    /// The one message of a node's chat box did not reach the agent: its
    /// words and the reason go back to that box, and the chat made for it
    /// leaves with its unused thread.
    fn return_ask(
        &mut self,
        position: usize,
        chip: ContextChip,
        text: &str,
        error: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(chat) = self.chats.get_mut(position) else {
            return;
        };
        let (asked, design) = (chat.asked.take(), chat.asked_of.take());
        if let Some(handle) = chat.handle.take() {
            agent_bridge::discard(&handle, window, cx);
        }
        if asked == Some(Asked::Took) {
            // The engineer's own empty chat stays, as it was before the
            // ask, with a draft it held.
            *chat = Chat { restore: chat.restore.take(), ticket: chat.ticket, ..Chat::new(chat.number) };
        } else {
            self.chats.remove(position);
            if position < self.current {
                self.current -= 1;
            } else if position == self.current {
                match self.chats.iter().rposition(|chat| !chat.archived) {
                    Some(open) => self.current = open,
                    None => {
                        self.chats.push(Chat::new(self.next_number));
                        self.next_number += 1;
                        self.current = self.chats.len() - 1;
                    }
                }
            }
        }
        // The box comes back only where the engineer can see it.
        let visible = Workspace::for_window(window, cx)
            .is_some_and(|workspace| visible_graph(&workspace.downgrade(), cx).is_some());
        self.graph.update(cx, |graph, cx| graph.node_chat_failed((chip, design), text, error, visible, window, cx));
    }

    fn thread_event(&mut self, number: usize, event: &AcpThreadEvent, cx: &mut Context<Self>) {
        let Some(position) = self.position_by_number(number) else { return };
        let chat = &mut self.chats[position];
        match event {
            AcpThreadEvent::NewEntry => {
                if let Some(handle) = &chat.handle
                    && matches!(
                        handle.thread.read(cx).entries().last(),
                        Some(acp_thread::AgentThreadEntry::ContextCompaction(_))
                    )
                {
                    // The summary that replaces the history keeps no selection
                    // or edit-mode line. What it was told of the engineer's
                    // edits stays told; later edits still go.
                    chat.named = None;
                    chat.edit_named = None;
                }
                if let Some(pending) = chat.native_drafts.as_mut()
                    && let Some(handle) = &chat.handle
                    && let Some(acp_thread::AgentThreadEntry::UserMessage(message)) = handle.thread.read(cx).entries().last()
                {
                    let attached: Vec<&str> =
                        message.content.blocks().filter_map(|block| split_attached(block.to_markdown(cx)).1).collect();
                    let names_selection = attached.iter().any(|text| text.contains(SELECTION_OPENING) || text.contains(EARLIER_OPENING));
                    let lines: Vec<[u8; 32]> = attached.iter().map(|text| fingerprint(text)).collect();
                    let matched = lines.iter().find_map(|digest| {
                        let index = pending.iter().position(|entry| entry.fingerprint == *digest)?;
                        pending.remove(index)
                    });
                    let design = self.graph.read(cx).design_identity().map(|(_, digest)| digest);
                    let entry = handle.thread.read(cx).entries().len() - 1;
                    // A message with no line leaves the selection its thread already names,
                    // and one sent from this page was recorded when it went.
                    let recorded = chat.sent_chips.borrow().contains_key(&entry);
                    if !lines.is_empty() && !recorded {
                        if let Some(context) = matched.filter(|context| context.design == design) {
                            self.current = position;
                            chat.archived = false;
                            if context.selection {
                                chat.named = Some(context.chips.iter().map(|chip| chip.key.clone()).collect());
                                chat.outline = context.chips;
                                chat.sent_chips.borrow_mut().insert(entry, chat.outline.clone());
                            }
                            if let Some(told) = told_after(chat.told, &context.edit) {
                                chat.told = Some(told);
                            }
                            if let Some(line) = context.edit.edit_mode {
                                chat.edit_named = Some(line);
                            }
                        } else {
                            if names_selection {
                                chat.named = None;
                                chat.outline = Rc::from([]);
                            }
                            chat.edit_named = None;
                        }
                        if names_selection {
                            let anchor = anchor_of(&chat.outline);
                            self.graph.update(cx, |graph, _| graph.remember_chat_anchor(&handle.conversation, anchor));
                        }
                    }
                }
                let from = chat.first + chat.rows.borrow().len();
                chat.sync(from.saturating_sub(1), cx);
                self.push_cards(cx);
                // A reply sent from the agent panel starts a turn this page did not send.
                self.animate(cx);
            }
            AcpThreadEvent::EntryUpdated(index) => chat.update_row(*index, cx),
            AcpThreadEvent::EntriesRemoved(_) => {
                chat.named = None;
                chat.edit_named = None;
                chat.first = usize::MAX;
                chat.sync(0, cx);
            }
            AcpThreadEvent::ToolAuthorizationRequested(_) | AcpThreadEvent::ToolAuthorizationReceived(_) => {
                // The pending permission moves between rows: project the
                // tool rows again, which are few compared with the text.
                let tools: Vec<usize> = chat
                    .rows
                    .borrow()
                    .iter()
                    .filter(|row| matches!(row.body, RowBody::Tool { .. }))
                    .map(|row| row.entry)
                    .collect();
                for index in tools {
                    chat.update_row(index, cx);
                }
            }
            AcpThreadEvent::StatusChanged
            | AcpThreadEvent::Stopped { .. }
            | AcpThreadEvent::Error
            | AcpThreadEvent::TitleUpdated => {
                self.push_cards(cx);
                self.animate(cx);
            }
            _ => return,
        }
        cx.notify();
    }

    /// Stop: drops a message still being prepared, else stops the turn.
    pub(crate) fn stop(&mut self, cx: &mut Context<Self>) -> Result<(), String> {
        if self.cancel_preparing(self.current) {
            self.push_cards(cx);
            cx.notify();
            return Ok(());
        }
        let handle = self
            .current_chat()
            .and_then(|chat| chat.handle.as_ref())
            .ok_or("Nothing is running in this chat")?;
        agent_bridge::stop(handle, cx)
    }

    /// A badge in the debugger's activity strip was clicked: that chat is
    /// current and its input has focus. Returns the module to show, and
    /// why Zed's agent panel could not show the chat's thread.
    pub(crate) fn reveal_chat(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) -> (Option<String>, Result<(), String>) {
        let Some(position) = self.position_of(key) else {
            return (None, Ok(()));
        };
        self.open_chat(position, cx).log_err();
        let Some(chat) = self.chats.get(position) else {
            return (None, Ok(()));
        };
        let revealed = chat.handle.as_ref().map_or(Ok(()), |handle| agent_bridge::reveal(handle, window, cx));
        let touched = chat.handle.as_ref().and_then(|handle| {
            recent_touches(&self.touches, &handle.conversation, Instant::now(), Duration::MAX)
                .find_map(|touch| touch.instance.clone())
        });
        (touched.or_else(|| anchor_of(&chat.outline)), revealed)
    }

    /// The host saw a `bkpt_system` call or link proposal.
    pub(crate) fn record_touch(&mut self, touch: AgentTouch, cx: &mut Context<Self>) {
        let ours = self
            .chats
            .iter()
            .any(|chat| chat.handle.as_ref().is_some_and(|handle| handle.conversation == touch.conversation));
        remember_touch(&mut self.touches, touch);
        if ours {
            self.push_cards(cx);
            self.animate(cx);
            cx.notify();
        }
    }

    fn summaries(&self, cx: &App) -> Vec<ChatSummary> {
        let own = self.chats
            .iter()
            .enumerate()
            .filter(|(_, chat)| !chat.archived && (chat.preparing || chat.handle.is_some()) && (chat.native_drafts.is_none() || !chat.outline.is_empty()))
            .map(|(position, chat)| ChatSummary {
                key: chat.key(),
                about: chat.outline.to_vec(),
                title: chat.title(cx),
                state: chat.badge_state(cx),
                current: position == self.current,
                label: None,
            });
        // A thread this panel already has as a chat gets no second badge.
        let external: Vec<crate::ExternalAgentChat> = self
            .external
            .iter()
            .filter(|external| {
                !self.chats.iter().any(|chat| {
                    chat.handle.as_ref().is_some_and(|handle| {
                        handle.conversation == external.key || handle.thread.entity_id() == external.thread.entity_id()
                    })
                })
            })
            .cloned()
            .collect();
        own.chain(external_summaries(&external, &self.hidden_external)).collect()
    }

    /// The bridge reported the project's external agent sessions.
    pub(crate) fn set_external_chats(&mut self, chats: Vec<crate::ExternalAgentChat>, cx: &mut Context<Self>) {
        self.hidden_external.retain(|key, _| chats.iter().any(|chat| &chat.key == key));
        self.external = chats;
        self.push_cards(cx);
    }

    /// The thread of an external agent session's badge.
    pub(crate) fn external_thread(&self, key: &str) -> Option<WeakEntity<acp_thread::AcpThread>> {
        self.external.iter().find(|chat| chat.key == key).map(|chat| chat.thread.clone())
    }

    fn push_cards(&mut self, cx: &mut Context<Self>) {
        let shown = badges(&self.summaries(cx));
        if shown == self.shown_cards {
            return;
        }
        self.shown_cards = shown;
        self.pushed.clear();
        self.push_to_new_debuggers(cx);
    }

    /// Gives the current badges to every debugger that does not have them,
    /// such as one opened after they changed.
    fn push_to_new_debuggers(&mut self, cx: &mut Context<Self>) {
        let debuggers: Vec<_> = self
            .debuggers
            .borrow()
            .iter()
            .filter_map(WeakEntity::upgrade)
            .filter(|debugger| !self.pushed.contains(&debugger.entity_id()))
            .collect();
        if debuggers.is_empty() {
            return;
        }
        self.pushed.extend(debuggers.iter().map(|debugger| debugger.entity_id()));
        let shown = self.shown_cards.clone();
        // Each debugger draws the badges with its own "AI highlights".
        cx.defer(move |cx| {
            for debugger in debuggers {
                let (cards, overflow) = shown.clone();
                debugger.update(cx, |debugger, cx| debugger.set_agent_cards(cards, overflow, cx));
            }
        });
    }

    fn highlights_enabled(&self, cx: &App) -> bool {
        self.debuggers
            .borrow()
            .iter()
            .find_map(WeakEntity::upgrade)
            .is_none_or(|debugger| debugger.read(cx).agent_highlights_enabled())
    }

    /// The modules and wires with the moving border now: what a chat whose
    /// thread is generating is about, and what it touched lately.
    fn working(&self, cx: &App) -> (Vec<String>, Vec<(String, String)>) {
        let now = Instant::now();
        let mut modules = Vec::new();
        let mut wires = Vec::new();
        let atlas = self.graph.read(cx).atlas();
        for chat in &self.chats {
            let Some(handle) = &chat.handle else {
                continue;
            };
            if handle.status(cx) == ThreadStatus::Idle {
                continue;
            }
            let first = chat.sent_chips.borrow().iter().min_by_key(|(entry, _)| **entry).map(|(_, chips)| chips.clone());
            for (instance, peer) in working_on(&chat.outline, first.as_deref().unwrap_or(&[]), |module, item| atlas.called(module, item)) {
                for module in [Some(&instance), peer.as_ref()].into_iter().flatten() {
                    if !modules.contains(module) {
                        modules.push(module.clone());
                    }
                }
                if let Some(peer) = peer {
                    wires.push((instance, peer));
                }
            }
            for touch in recent_touches(&self.touches, &handle.conversation, now, TOUCH_WINDOW) {
                for instance in touch.instance.iter().chain(touch.peer.iter()) {
                    if !modules.contains(instance) {
                        modules.push(instance.clone());
                    }
                }
                if let (Some(instance), Some(peer)) = (&touch.instance, &touch.peer) {
                    wires.push((instance.clone(), peer.clone()));
                }
            }
            for (path, _) in chat.edits.iter().filter(|(_, at)| now.saturating_duration_since(*at) < TOUCH_WINDOW) {
                for card in atlas.file_named(path) {
                    if !modules.contains(card) {
                        modules.push(card.clone());
                    }
                }
            }
        }
        (modules, wires)
    }

    /// Whether a window shows the graph now. The page is drawn nowhere else.
    fn graph_presented(&self, cx: &App) -> bool {
        self.debuggers
            .borrow()
            .iter()
            .filter_map(WeakEntity::upgrade)
            .any(|debugger| debugger.read(cx).panel_is_active(bkpt_debug_ui::PanelKind::CapabilityGraph))
    }

    /// A window shows the graph again: a turn still going is drawn moving
    /// again. The frames end with the redraw a pending wait would have made.
    pub(crate) fn resume_border(&mut self, cx: &mut Context<Self>) {
        if !self.working(cx).0.is_empty() {
            self.animate(cx);
        }
    }

    /// Redraws the page, and only the page, while a border moves; stops
    /// when nothing is being worked on, after one last redraw, and while no
    /// window shows the graph.
    fn animate(&mut self, cx: &mut Context<Self>) {
        let waits = !self.highlights_enabled(cx) || cx.reduce_motion() || !self.graph_presented(cx);
        // A wait gives way to the frames once they may run, or a turn that
        // starts during it would stand still; the frames end with the same redraw.
        if self.animation.is_some() && (self.frames || waits) {
            return;
        }
        self.frames = !waits;
        if waits {
            // Nothing moves, or no window shows it move: one redraw when the
            // marks run out, which the activity strip's badges also follow.
            self.animation = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(TOUCH_WINDOW).await;
                this.update(cx, |this, cx| {
                    this.animation = None;
                    this.push_cards(cx);
                    cx.notify();
                })
                .log_err();
            }));
            return;
        }
        self.animation = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(FRAME).await;
                let going = this
                    .update(cx, |this, cx| {
                        cx.notify();
                        // Turning "AI highlights" off or reduced motion on
                        // while it runs stops the frames at once.
                        let working = !this.working(cx).0.is_empty();
                        let going = border_moves(working, this.highlights_enabled(cx), cx.reduce_motion(), this.graph_presented(cx));
                        if !going {
                            this.animation = None;
                            this.push_cards(cx);
                            if working {
                                // The frames stopped mid-turn: the marks still run out.
                                this.animate(cx);
                            }
                        }
                        going
                    })
                    .unwrap_or(false);
                if !going {
                    break;
                }
            }
        }));
    }

    fn overlay(&self, p: Palette, cx: &App) -> AnyElement {
        let shapes = self.graph.read(cx).shapes.clone();
        let highlights = self.highlights_enabled(cx);
        let (working, wires) = if highlights { self.working(cx) } else { Default::default() };
        let reads: Vec<String> = if highlights {
            self.current_chat().map(|chat| chat.reads.iter().cloned().collect()).unwrap_or_default()
        } else {
            Vec::new()
        };
        let topology = self.graph.read(cx).topology.latest().clone();
        let still = cx.reduce_motion();
        let phase = running_border::phase(self.epoch.elapsed());
        let calm = p.accent;
        let lit = move |tint: f32| alpha(p.ok, 0.25 * tint);
        canvas(
            |_, _, _| (),
            move |_, _, window, _| {
                let covers = shapes.covers.borrow();
                let shapes = shapes.drawn.borrow();
                let visible = |shape: &Shape| {
                    let over = covers.iter().filter(|(level, _)| *level > shape.level);
                    uncovered(shape.clip, over.map(|(_, bounds)| *bounds))
                };
                let marked = if working.is_empty() {
                    HashSet::new()
                } else {
                    let drawn = shapes
                        .iter()
                        .filter_map(|shape| match (&shape.key, &shape.kind) {
                            (ShapeKey::Module(module), ShapeKind::Rect { bounds, .. }) => {
                                visible(shape).iter().any(|part| bounds.intersects(part)).then_some(module.as_str())
                            }
                            (ShapeKey::Module(module), _) => Some(module.as_str()),
                            _ => None,
                        })
                        .collect();
                    marked_modules(&working, |id| inside::parent(id).or_else(|| topology.parent(id)), &drawn)
                };
                for shape in shapes.iter() {
                    let (moving, read) = match &shape.key {
                        ShapeKey::Module(instance) => (marked.contains(instance.as_str()), false),
                        ShapeKey::Wire(first, second) => (
                            wires.iter().any(|(a, b)| (a == first && b == second) || (a == second && b == first)),
                            false,
                        ),
                        ShapeKey::File(path) => {
                            (false, reads.iter().any(|read| agent_bridge::read_matches(read, path)))
                        }
                    };
                    if !(moving || read) {
                        continue;
                    }
                    for part in visible(shape) {
                        window.with_content_mask(Some(ContentMask { bounds: part }), |window| match &shape.kind {
                            ShapeKind::Rect { bounds, radius } => {
                                if read {
                                    window.paint_quad(fill(*bounds, lit(shape.tint)));
                                }
                                if moving {
                                    let around = bounds.dilate(px(6.));
                                    if still {
                                        window.paint_quad(quad(around, *radius + px(6.), transparent_black(), px(2.), calm, BorderStyle::Solid));
                                    } else {
                                        running_border::paint_rounded_rectangle(around, *radius + px(6.), phase, running_border::STROKE, window);
                                    }
                                }
                            }
                            ShapeKind::Circle { center, radius } => {
                                if moving && !still {
                                    running_border::paint_circle(*center, *radius + px(8.), phase, running_border::STROKE, window);
                                }
                                for (on, grow, width, color) in [
                                    (read, px(4.), px(3.), Hsla::from(p.ok)),
                                    (moving && still, px(8.), px(2.), Hsla::from(calm)),
                                ] {
                                    if on {
                                        let reach = *radius + grow;
                                        window.paint_quad(quad(
                                            Bounds::new(*center - point(reach, reach), size(reach * 2., reach * 2.)),
                                            reach,
                                            transparent_black(),
                                            width,
                                            color,
                                            BorderStyle::Solid,
                                        ));
                                    }
                                }
                            }
                            ShapeKind::Path(points) => {
                                if still {
                                    for pair in points.windows(2) {
                                        if let [start, end] = pair {
                                            crate::radial::paint_line(*start, *end, 3., calm, window);
                                        }
                                    }
                                } else {
                                    running_border::paint_line(points, phase, 3., window);
                                }
                            }
                        });
                    }
                }
            },
        )
        .absolute()
        .inset_0()
        .into_any_element()
    }

    /// What the `graph-chat report` automation hook returns.
    #[cfg(feature = "automation")]
    pub(crate) fn report(&self, limit: usize, cx: &App) -> Value {
        let selection = &self.graph.read(cx).selection;
        let chip = |chip: &ContextChip| json!({"key": chip.key, "label": chip.label.as_ref()});
        let (working, wires) = self.working(cx);
        let chats: Vec<Value> = self
            .chats
            .iter()
            .map(|chat| {
                let rows = chat.rows.borrow();
                let sent = chat.sent_chips.borrow();
                let skip = rows.len().saturating_sub(limit);
                json!({
                    "n": chat.number,
                    "title": chat.title(cx).as_ref(),
                    "badge": badge_label(&chat.outline),
                    "draft": chat.restore,
                    "archived": chat.archived,
                    "state": chat.state(cx),
                    "thread_id": chat.handle.as_ref().map(|handle| handle.thread_id.to_key_string()),
                    "conversation": chat.handle.as_ref().map(|handle| handle.conversation.clone()),
                    "counts": chat.counts().line(),
                    "error": chat.error.as_ref().map(|error| error.to_string()),
                    "outline": chat.outline.iter().map(chip).collect::<Vec<_>>(),
                    "reads": chat.reads.iter().cloned().collect::<Vec<_>>(),
                    "row_count": rows.len(),
                    "rows": rows.iter().enumerate().skip(skip).map(|(position, row)| {
                        row_report(position, row, sent.get(&row.entry), cx)
                    }).collect::<Vec<_>>(),
                })
            })
            .collect();
        let lit_reads: Vec<String> =
            self.current_chat().map(|chat| chat.reads.iter().cloned().collect()).unwrap_or_default();
        let highlighted = json!({
            "outline": [],
            "working": working,
            "wires": wires,
            "lit_reads": lit_reads,
            "enabled": self.highlights_enabled(cx),
        });
        let badges: Vec<Value> = self
            .shown_cards
            .0
            .iter()
            .map(|card| {
                json!({
                    "key": card.key.as_ref(), "label": card.module.as_ref(), "title": card.title.as_ref(),
                    "instance": card.instance, "state": card.state.name(), "current": card.current,
                })
            })
            .collect();
        let open_chats: Vec<usize> = self.chats.iter().filter(|chat| !chat.archived).map(|chat| chat.number).collect();
        let archived_chats: Vec<usize> = self.chats.iter().filter(|chat| chat.archived).map(|chat| chat.number).collect();
        let mut report = serde_json::Map::new();
        // Compatibility fields describe the retired embedded chat surface.
        report.insert("surface".into(), json!("agent_panel"));
        report.insert("open".into(), json!(false));
        report.insert("open_requested".into(), json!(false));
        report.insert("current".into(), json!(self.current_chat().map(|chat| chat.number)));
        report.insert("selection".into(), Value::Array(selection.iter().map(chip).collect()));
        report.insert("chips".into(), Value::Array(selection.iter().map(chip).collect()));
        report.insert("chats".into(), Value::Array(chats));
        report.insert("highlighted".into(), highlighted);
        report.insert("open_chats".into(), json!(open_chats));
        report.insert("archived_chats".into(), json!(archived_chats));
        report.insert("history_open".into(), json!(false));
        report.insert("badges".into(), Value::Array(badges));
        report.insert("badges_overflow".into(), json!(self.shown_cards.1));
        report.insert("node_box".into(), self.graph.read(cx).node_chat_report(cx));
        report.insert("error".into(), json!(self.error.as_ref().map(|error| error.to_string())));
        Value::Object(report)
    }

    /// The `graph-chat` automation hook.
    #[cfg(feature = "automation")]
    pub(crate) fn automate(&mut self, request: &Value, window: &mut Window, cx: &mut Context<Self>) -> Result<Value, String> {
        match request["operation"].as_str().unwrap_or("report") {
            "send" => {
                let text = request["text"].as_str().ok_or("text required")?.to_owned();
                let chips: Rc<[ContextChip]> = match request["selection"].as_array() {
                    Some(given) => self.explicit_chips(given, cx)?.into(),
                    None => self.graph.read(cx).selection.clone(),
                };
                let number = self.current_chat().map(|chat| chat.number).ok_or("No chat is open")?;
                self.send(number, text, chips, StartAgent::Zed, window, cx)?;
                Ok(json!({"sent": true, "chat": self.current_chat().map(|chat| chat.number)}))
            }
            // What a node's chat box does with its message, without the box.
            "ask" => {
                let text = request["text"].as_str().ok_or("text required")?.to_owned();
                let given = request["selection"].as_array().ok_or("selection required: the node the chat is about")?;
                let chips: Rc<[ContextChip]> = self.explicit_chips(given, cx)?.into();
                self.ask(text, chips, window, cx)?;
                Ok(json!({"asked": true, "chat": self.current_chat().map(|chat| chat.number)}))
            }
            // Drives the chat box open on a node: its words, Enter, Escape.
            "node-box" => self.graph.update(cx, |graph, cx| graph.automate_node_chat(request, window, cx)),
            "stop" => self.stop(cx).map(|()| json!({"stopped": true})),
            "new" => {
                self.new_chat(cx);
                Ok(json!({"chat": self.current_chat().map(|chat| chat.number)}))
            }
            action @ ("open" | "archive" | "unarchive") => {
                let position = match (&request["id"], request["index"].as_u64()) {
                    (Value::Number(id), _) => self.position_of(&id.to_string()),
                    (Value::String(id), _) => self.position_of(id),
                    (_, Some(index)) => usize::try_from(index).ok().filter(|index| *index < self.chats.len()),
                    _ => Some(self.current),
                }
                .ok_or("No such chat: pass id (the chat number) or index")?;
                match action {
                    "open" => {
                        self.open_chat(position, cx)?;
                        if let Some(handle) = &self.chats[position].handle {
                            agent_bridge::reveal(handle, window, cx)?;
                        }
                    }
                    "archive" => self.archive_chat(position, cx)?,
                    _ => self.unarchive_chat(position, cx)?,
                }
                Ok(json!({"chat": self.chats.get(position).map(|chat| chat.number), "current": self.current_chat().map(|chat| chat.number)}))
            }
            "report" => Ok(self.report(request["limit"].as_u64().map_or(64, |limit| limit as usize), cx)),
            _ => Err("Unknown graph-chat action: use send, ask, node-box, stop, new, open, archive, unarchive or report".into()),
        }
    }

    /// Chips a test names instead of the live selection.
    #[cfg(feature = "automation")]
    fn explicit_chips(&self, given: &[Value], cx: &App) -> Result<Vec<ContextChip>, String> {
        let topology = self.graph.read(cx).topology.latest();
        let name = |instance: &str| topology.layer_label(instance).to_owned();
        given
            .iter()
            .map(|item| {
                let text = |key: &str| item[key].as_str().map(str::to_owned);
                let instance = text("instance").ok_or("each selection item needs instance")?;
                let module = name(&instance);
                Ok(match (text("peer"), text("contact"), text("item")) {
                    (Some(peer), _, _) => {
                        let peer_name = name(&peer);
                        ContextChip::pair((instance, module), (peer, peer_name), text("via"))
                    }
                    (None, Some(contact), _) => ContextChip::contact(instance, module, contact),
                    (None, None, Some(found)) => ContextChip::item(instance, module, found),
                    (None, None, None) => ContextChip::module(instance, module),
                })
            })
            .collect()
    }
}

#[cfg(feature = "automation")]
fn row_report(position: usize, row: &TranscriptRow, chips: Option<&Rc<[ContextChip]>>, cx: &App) -> Value {
    let (kind, text, status, options) = match &row.body {
        RowBody::User { text, .. } => ("user", split_attached(text).0.to_owned(), None, Vec::new()),
        RowBody::Assistant { markdowns, thinking } => {
            let mut text = String::new();
            for markdown in markdowns {
                let source = markdown.read(cx).source();
                text.extend(source.chars().take(2000usize.saturating_sub(text.len())));
            }
            if text.is_empty() && *thinking {
                text.push_str("Thinking");
            }
            ("assistant", text, None, Vec::new())
        }
        RowBody::Tool { line, mark, permission, .. } => (
            if permission.is_some() { "permission" } else { "tool" },
            line.to_string(),
            Some(mark.name()),
            permission
                .as_ref()
                .map(|permission| permission.choices.iter().map(|choice| choice.label.to_string()).collect())
                .unwrap_or_default(),
        ),
        RowBody::Note(text) => ("note", text.to_string(), None, Vec::new()),
    };
    json!({
        "n": position,
        "entry": row.entry,
        "kind": kind,
        "text": text,
        "status": status,
        "options": options,
        "permission_content": match &row.body {
            RowBody::Tool { permission: Some(permission), .. } => Some(permission.content.to_string()),
            _ => None,
        },
        "attached_blocks": match &row.body {
            RowBody::User { attachments, .. } => *attachments,
            _ => 0,
        },
        "context_bytes": match &row.body {
            RowBody::User { text, .. } => split_attached(text).1.map(str::len),
            _ => None,
        },
        "chips": chips.map(|chips| chips.iter().map(|chip| chip.label.to_string()).collect::<Vec<_>>()).unwrap_or_default(),
    })
}

/// Whether the working border keeps moving: something is worked on, the
/// marks are wanted and may move, and a window shows the graph. A turn is
/// not forgotten while the graph is hidden; only its frames stop.
fn border_moves(working: bool, highlights: bool, reduce_motion: bool, presented: bool) -> bool {
    working && highlights && !reduce_motion && presented
}

impl Render for ChatPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = current_palette(cx);
        for handle in self.discards.drain(..) {
            window.defer(cx, move |window, cx| agent_bridge::discard(&handle, window, cx));
        }
        self.push_to_new_debuggers(cx);
        div()
            .id("system-graph-page")
            .size_full()
            .relative()
            .child(self.graph.clone().cached(StyleRefinement::default().size_full()))
            .when(!ai_disabled(cx), |page| page.child(self.overlay(p, cx)))
    }
}

#[cfg(test)]
mod tests {
    // Named, not globbed: `gpui::*` would bring its own `test` attribute.
    use super::{
        AgentCardState, AgentTouch, ChatSummary, ContextChip, ContextRequest, MAX_BADGES, MAX_NAMED,
        MAX_TOUCHES, anchor_of, badge_label, badges, border_moves, chat_scope, compose, external_summaries, front_trim,
        marked_modules, recent_touches, remember_touch, requests, selection_line, split_attached, uncovered,
    };
    use gpui::{Bounds, WeakEntity, point, px, size};
    use std::collections::HashMap;

    #[test]
    fn a_shape_is_marked_only_where_nothing_covers_it() {
        let bounds = |x: f32, y: f32, width: f32, height: f32| Bounds::new(point(px(x), px(y)), size(px(width), px(height)));
        let area = |parts: &[Bounds<gpui::Pixels>]| {
            parts.iter().map(|part| f32::from(part.size.width) * f32::from(part.size.height)).sum::<f32>()
        };
        let clip = bounds(0., 0., 100., 60.);
        assert_eq!(uncovered(clip, [].into_iter()), vec![clip]);
        assert_eq!(uncovered(clip, [bounds(200., 0., 10., 10.)].into_iter()), vec![clip]);
        assert!(uncovered(clip, [bounds(-5., -5., 200., 200.)].into_iter()).is_empty());
        for (cover, left) in [
            (bounds(20., 10., 30., 20.), 6000. - 600.),
            (bounds(80., 40., 50., 50.), 6000. - 400.),
            (bounds(-10., 20., 200., 10.), 6000. - 1000.),
        ] {
            let parts = uncovered(clip, [cover].into_iter());
            assert_eq!(area(&parts), left);
            assert!(parts.iter().all(|part| part.intersect(&cover).is_empty()), "{parts:?} under {cover:?}");
        }
        let covers = [bounds(0., 0., 50., 60.), bounds(40., 0., 20., 60.)];
        assert_eq!(uncovered(clip, covers.into_iter()), vec![bounds(60., 0., 40., 60.)]);
    }

    #[test]
    fn the_border_moves_only_while_a_window_shows_the_graph() {
        assert!(border_moves(true, true, false, true));
        assert!(!border_moves(true, true, false, false), "no frames while no window shows the graph");
        assert!(!border_moves(false, true, false, true), "the turn ended");
        assert!(!border_moves(true, false, false, true), "AI highlights are off");
        assert!(!border_moves(true, true, true, true), "reduced motion");
    }

    #[test]
    fn work_inside_a_module_is_marked_on_the_nearest_module_drawn() {
        let parent = |module: &str| match module {
            "pump_a" => Some("left"),
            "pump_b" => Some("right"),
            "left" | "right" => Some("rig"),
            _ => None,
        };
        let working = ["pump_a".to_owned(), "pump_b".to_owned(), "elsewhere".to_owned()];
        let marked = |drawn: &[&str]| {
            let mut marked: Vec<_> = marked_modules(&working, parent, &drawn.iter().copied().collect()).into_iter().collect();
            marked.sort_unstable();
            marked
        };
        assert_eq!(marked(&["left", "right"]), ["left", "right"]);
        assert_eq!(marked(&["left", "pump_a", "right"]), ["pump_a", "right"], "only the innermost one is marked");
        assert_eq!(marked(&["rig"]), ["rig"], "two inside the same module mark it once");
        assert!(marked(&["other"]).is_empty());
    }

    #[test]
    fn a_diagram_is_marked_in_every_layer_that_shows_it_and_else_on_its_module() -> anyhow::Result<()> {
        use super::super::diagram_list::tests::{MCU, charging, drawn};
        use super::inside::{self, Stop};
        use anyhow::Context as _;
        let (_, atlas) = drawn(&[charging("Charging", None)?])?;
        let diagram = atlas.diagrams().first().context("a diagram")?.clone();
        let working = [diagram.clone()];
        let marked = |drawn: &[&str]| {
            marked_modules(&working, inside::parent, &drawn.iter().copied().collect()).into_iter().map(str::to_owned).collect::<Vec<_>>()
        };
        assert_eq!(marked(&[MCU, &diagram]), [diagram.clone()]);
        assert_eq!(marked(&[MCU]), [MCU], "the layer around the module shows no diagram");
        // In the layer of a file its card is recorded as the one on the module.
        let there = inside::SheetCard { leads: Some(diagram.clone()), ..atlas.card(&diagram).context("its card")?.clone() };
        let file = inside::below(MCU, &Stop::File { path: "src/charge.c".to_owned() });
        assert_eq!(marked(&[there.home(&inside::below(&file, &there.stop))]), [diagram.clone()]);
        Ok(())
    }

    #[test]
    fn a_file_is_worked_on_only_when_its_edit_was_seen_going_on() {
        use super::{MAX_READS, RowBody, ToolMark, TranscriptRow, agent_bridge, remember_files};
        use std::collections::VecDeque;
        let row = |path: &str, mark: ToolMark| TranscriptRow {
            entry: 0,
            body: RowBody::Tool {
                line: "edit".into(),
                mark,
                facts: agent_bridge::ToolFacts { edit: Some(path.to_owned()), ..Default::default() },
                permission: None,
            },
        };
        let (mut reads, mut edits) = (VecDeque::new(), VecDeque::new());
        remember_files(&row("old.c", ToolMark::Done), &mut reads, &mut edits);
        assert!(edits.is_empty(), "an old thread was read");
        for mark in [ToolMark::Pending, ToolMark::Running, ToolMark::Done] {
            remember_files(&row("main.c", mark), &mut reads, &mut edits);
        }
        assert_eq!(edits.iter().map(|(path, _)| path.as_str()).collect::<Vec<_>>(), ["main.c"]);
        for index in 0..MAX_READS {
            remember_files(&row(&format!("f{index}.c"), ToolMark::Running), &mut reads, &mut edits);
        }
        assert_eq!((edits.len(), reads.len()), (MAX_READS, 0));
        assert!(edits.iter().all(|(path, _)| path != "main.c"));
    }

    #[test]
    fn a_chat_about_a_file_is_marked_on_its_card_or_else_on_the_module() {
        use super::working_on;
        let called = |module: &str, item: &str| (module == "pump" && item == "src/main.c").then(|| "the card".to_owned());
        let chip = |item: &str| ContextChip::item("pump".into(), "Pump driver".into(), item.into());
        let card = ("the card".to_owned(), None);
        assert_eq!(working_on(&[chip("src/main.c")], &[], called), [card.clone()]);
        assert_eq!(working_on(&[], &[chip("src/main.c")], called), [card], "a reply that names nothing");
        assert_eq!(working_on(&[chip("src/gone.c")], &[], called), [("pump".to_owned(), None)]);
    }

    #[test]
    fn a_working_chat_is_marked_on_what_it_names_or_else_where_it_began() {
        let pump = ContextChip::module("pump".into(), "Pump driver".into());
        let layer = ContextChip::layer("tankguard".into(), "TankGuard".into());
        let began = [pump.clone()];
        assert_eq!(chat_scope(&began, &began), [("pump".to_owned(), None)]);
        assert_eq!(chat_scope(&[], &began), [("pump".to_owned(), None)], "a reply that names nothing stays on the module the thread began on");
        assert_eq!(chat_scope(&[layer.clone()], &began), [("pump".to_owned(), None)], "the open layer is no module to mark");
        let sensor = ContextChip::module("sensor".into(), "Level sensor".into());
        assert_eq!(chat_scope(&[layer, sensor], &began), [("sensor".to_owned(), None)], "a message about another module moves the mark there");
        assert!(chat_scope(&[], &[]).is_empty());
    }

    #[test]
    fn only_an_edit_line_starts_what_a_thread_was_told_and_the_count_never_goes_back() {
        use super::{EditLines, told_after};
        let lines = |lines: &[&str], told: u64| EditLines { lines: lines.iter().map(|line| (*line).to_owned()).collect(), edit_mode: None, told };
        assert_eq!(told_after(None, &lines(&[], 4)), None, "a selection line alone tells nothing of edits");
        assert_eq!(told_after(None, &lines(&["System Graph edit mode: on for \"a\"."], 4)), Some(4));
        assert_eq!(told_after(Some(6), &lines(&[], 6)), Some(6));
        assert_eq!(told_after(Some(7), &lines(&["Engineer's System Graph edits: x."], 5)), Some(7), "a draft composed earlier lands later");
    }

    #[test]
    fn the_edit_lines_stay_out_of_the_transcript_like_the_selection_line() {
        let text = "Add a horn.\n\nSystem Graph edit mode: on for \"system-graph/pump.system.json\"; no suggestion batch is open.\n\nEngineer's System Graph edits: discarded batch \"b-3\".";
        assert_eq!(
            split_attached(text),
            ("Add a horn.", Some("System Graph edit mode: on for \"system-graph/pump.system.json\"; no suggestion batch is open.\n\nEngineer's System Graph edits: discarded batch \"b-3\".")),
        );
        assert_eq!(
            split_attached("Why?\n\nEngineer's System Graph edits: kept from batch \"b-1\" revision 2: driver as root/driver."),
            ("Why?", Some("Engineer's System Graph edits: kept from batch \"b-1\" revision 2: driver as root/driver.")),
            "an edits line alone"
        );
    }

    #[test]
    fn a_failed_message_comes_back_ahead_of_the_next_draft() {
        assert_eq!(super::restored("Why is PD11 low?", ""), "Why is PD11 low?");
        assert_eq!(super::restored("Why is PD11 low?", "and PC13"), "Why is PD11 low? and PC13", "nothing typed is lost");
        assert_eq!(super::restored("", "and PC13"), "and PC13");
    }
    use std::{collections::VecDeque, time::{Duration, Instant}};

    fn named(instance: &str, name: &str) -> (String, String) {
        (instance.to_owned(), name.to_owned())
    }

    #[test]
    fn context_requests_go_most_specific_first_and_once_each() {
        let chips = [
            ContextChip::layer("root".into(), "Tank".into()),
            ContextChip::module("root/controller".into(), "Controller".into()),
            ContextChip::contact("root/controller".into(), "Controller".into(), "TX".into()),
            ContextChip::item("root/controller".into(), "Controller".into(), "main.c".into()),
            ContextChip::pair(named("root/controller", "Controller"), named("root/panel", "Panel"), Some("UART1".into())),
        ];
        let asked: Vec<ContextRequest> = requests(&chips).into_iter().map(|(request, _)| request).collect();
        assert_eq!(
            asked,
            vec![
                ContextRequest { instance: "root/controller".into(), peer: None, contact: Some("TX".into()) },
                ContextRequest { instance: "root/controller".into(), peer: None, contact: None },
                ContextRequest { instance: "root/controller".into(), peer: Some("root/panel".into()), contact: None },
                ContextRequest { instance: "root".into(), peer: None, contact: None },
            ],
            "the item asks the owning module's context, which the module chip shares"
        );
        assert_eq!(anchor_of(&chips).as_deref(), Some("root/controller"));
        assert_eq!(anchor_of(&chips[..1]).as_deref(), Some("root"));
        assert_eq!(anchor_of(&[]), None);
    }

    #[test]
    fn a_message_names_the_selection_in_one_line_and_only_when_it_is_new() {
        let chips = [
            ContextChip::item("root/controller".into(), "Controller".into(), "main.c".into()),
            ContextChip::pair(named("root/controller", "Controller"), named("root/panel", "Panel"), Some("UART1".into())),
            ContextChip::contact("root/panel".into(), "Panel".into(), "TX".into()),
        ];
        let blocks = compose("  Why does it reset?  ", &chips, false);
        assert_eq!(
            blocks,
            vec![
                "Why does it reset?".to_owned(),
                "\n\nSelected in System Graph: main.c in Controller (instance \"root/controller\"); Panel TX (instance \"root/panel\", contact \"TX\"); Controller and Panel (UART1) (instance \"root/controller\", peer \"root/panel\").".to_owned(),
            ],
            "the words, then one line with the arguments context takes: no reply is attached"
        );
        let joined = blocks.concat();
        assert_eq!(
            split_attached(&joined),
            ("Why does it reset?", Some(&blocks[1][2..])),
            "the transcript shows the words apart from the line"
        );
        assert_eq!(split_attached("Only words"), ("Only words", None));
        assert_eq!(
            split_attached("Why?\n\nThis is the current bkpt_system context for Panel, design snapshot unsaved."),
            ("Why?", Some("This is the current bkpt_system context for Panel, design snapshot unsaved.")),
            "a block an earlier Studio attached stays out of the transcript"
        );

        assert_eq!(compose("And now?", &chips, true), vec!["And now?".to_owned()], "the thread already names these chips");
        assert_eq!(compose("Hello", &[], false), vec!["Hello".to_owned()], "no chips, no line");
        assert_eq!(compose("", &chips, true).concat(), "", "the composer attaches nothing");

        let many: Vec<ContextChip> = (0..MAX_NAMED + 3)
            .map(|index| ContextChip::module(format!("root/m{index}"), format!("Module {index}")))
            .collect();
        let line = selection_line(&many).unwrap_or_default();
        assert_eq!(line.matches("instance").count(), MAX_NAMED, "a large selection stays one bounded line");
        assert!(line.ends_with("; and 3 more."), "{line}");
        assert!(!line.contains('\n') && !line.contains('\u{2014}'));

        let nets = [
            ContextChip::pair(named("root/controller", "Controller"), named("root/panel", "Panel"), Some("UART1".into())),
            ContextChip::pair(named("root/controller", "Controller"), named("root/panel", "Panel"), Some("SPI".into())),
        ];
        assert_eq!(
            selection_line(&nets).as_deref(),
            Some("Selected in System Graph: Controller and Panel (UART1), Controller and Panel (SPI) (instance \"root/controller\", peer \"root/panel\")."),
            "two nets between the same modules are both named"
        );

        let odd = [ContextChip::contact("root/a\"b".into(), "Two\nlines".into(), "TX".into())];
        assert_eq!(
            selection_line(&odd).as_deref(),
            Some("Selected in System Graph: Two lines TX (instance \"root/a\\\"b\", contact \"TX\")."),
            "a name cannot break the line or an argument"
        );
    }

    #[test]
    fn touches_expire_and_stay_bounded() {
        let start = Instant::now();
        let mut ring = VecDeque::new();
        for index in 0..(MAX_TOUCHES + 4) {
            remember_touch(
                &mut ring,
                AgentTouch {
                    conversation: if index % 2 == 0 { "a".into() } else { "b".into() },
                    instance: Some(format!("root/{index}")),
                    peer: None,
                    contact: None,
                    operation: "context".into(),
                    at: start + Duration::from_secs(index as u64),
                },
            );
        }
        assert_eq!(ring.len(), MAX_TOUCHES);
        let now = start + Duration::from_secs((MAX_TOUCHES + 3) as u64);
        let recent: Vec<_> = recent_touches(&ring, "b", now, Duration::from_secs(3))
            .filter_map(|touch| touch.instance.clone())
            .collect();
        assert_eq!(recent, vec![format!("root/{}", MAX_TOUCHES + 3), format!("root/{}", MAX_TOUCHES + 1)]);
        assert_eq!(recent_touches(&ring, "c", now, Duration::MAX).count(), 0);
    }

    #[test]
    fn badges_are_named_by_what_the_last_message_was_about_and_bounded() {
        let module = |id: &str, name: &str| ContextChip::module(id.into(), name.into());
        assert_eq!(badge_label(&[]), "New chat");
        assert_eq!(badge_label(&[ContextChip::layer("root".into(), "TankGuard".into())]), "TankGuard");
        assert_eq!(
            badge_label(&[
                module("root/controller", "Controller board"),
                ContextChip::pair(named("root/controller", "Controller board"), named("root/panel", "Panel"), None),
            ]),
            "Controller board + Controller board + Panel link"
        );
        assert_eq!(
            badge_label(&[module("a", "A"), module("b", "B"), module("c", "C"), module("d", "D")]),
            "A + B +2"
        );
        let summary = |key: usize, current: bool| ChatSummary {
            key: key.to_string(),
            about: vec![module("root/controller", "Controller board")],
            title: format!("Chat {key}").into(),
            state: if key == 3 { AgentCardState::Generating } else { AgentCardState::Idle },
            current,
            label: None,
        };
        let chats: Vec<ChatSummary> = (1..=15).map(|key| summary(key, key == 1)).collect();
        let (shown, overflow) = badges(&chats);
        assert_eq!(shown.len(), MAX_BADGES);
        assert_eq!(overflow, 3);
        assert!(shown.first().is_some_and(|card| card.current && card.key.as_ref() == "1"), "the current chat is always shown");
        assert_eq!(shown.last().map(|card| card.key.to_string()), Some("15".into()));
        assert_eq!(shown[0].instance.as_deref(), Some("root/controller"));
        let (few, none) = badges(&chats[..3]);
        assert_eq!((few.len(), none), (3, 0));
        assert_eq!(few[2].state, AgentCardState::Generating);
    }

    #[test]
    fn external_sessions_are_badged_by_agent_and_a_closed_one_waits_for_the_next_call() {
        let external = |key: &str, calls_started: u64, state| crate::ExternalAgentChat {
            key: key.into(),
            label: "Codex".into(),
            title: None,
            state,
            calls_started,
            thread: WeakEntity::new_invalid(),
        };
        let chats = vec![
            external("codex:1", 1, crate::ExternalAgentState::Waiting),
            external("codex:2", 3, crate::ExternalAgentState::Generating),
        ];
        let mut hidden = HashMap::new();
        let shown: Vec<ChatSummary> = external_summaries(&chats, &hidden).collect();
        let (cards, _) = badges(&shown);
        assert_eq!(cards.len(), 2);
        assert_eq!(cards[0].module.as_ref(), "Codex", "no context chips: the agent's name");
        assert_eq!(cards[0].state, AgentCardState::Waiting);
        assert_eq!(cards[1].state, AgentCardState::Generating);

        hidden.insert("codex:2".to_owned(), 3);
        let keys = |hidden: &HashMap<String, u64>, chats: &[crate::ExternalAgentChat]| {
            external_summaries(chats, hidden).map(|chat| chat.key).collect::<Vec<_>>()
        };
        assert_eq!(keys(&hidden, &chats), ["codex:1"], "closed until its next call");
        let later = vec![external("codex:1", 1, crate::ExternalAgentState::Idle), external("codex:2", 4, crate::ExternalAgentState::Generating)];
        assert_eq!(keys(&hidden, &later), ["codex:1", "codex:2"], "the next call brings it back");

        let module = |id: &str, name: &str| ContextChip::module(id.into(), name.into());
        let own = (1..=MAX_BADGES).map(|key| ChatSummary {
            key: key.to_string(),
            about: vec![module("root/controller", "Controller board")],
            title: format!("Chat {key}").into(),
            state: AgentCardState::Idle,
            current: key == 1,
            label: None,
        });
        let all: Vec<ChatSummary> = own.chain(external_summaries(&chats, &HashMap::new())).collect();
        let (cards, overflow) = badges(&all);
        assert_eq!((cards.len(), overflow), (MAX_BADGES, 2));
        assert!(cards.iter().any(|card| card.current && card.key.as_ref() == "1"), "the current System Graph chat stays");
    }

    #[test]
    fn a_long_transcript_drops_rows_from_the_front_only() {
        assert_eq!(front_trim(0, 0, 10), 0);
        assert_eq!(front_trim(0, 3, 10), 3);
        assert_eq!(front_trim(5, 7, 10), 2);
        assert_eq!(front_trim(5, 40, 10), 10, "never more than there are");
        assert_eq!(front_trim(7, 5, 10), 0, "a smaller first entry is a rebuild, not a trim");
    }
}
