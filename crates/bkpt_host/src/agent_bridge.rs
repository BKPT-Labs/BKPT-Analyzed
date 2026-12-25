// SPDX-License-Identifier: GPL-3.0-or-later

//! Drives Zed agent threads for Studio: the System Graph chat and the
//! automation hooks. One conversation is one Zed thread; Zed's agent panel
//! shows the same thread.

use acp_thread::{
    AcpThread, AcpThreadEvent, AgentThreadEntry, AssistantMessageChunk, PermissionOptions,
    ThreadStatus, ToolCall, ToolCallContent, ToolCallStatus,
};
use agent_client_protocol::v2::schema::PermissionOptionKind;
use agent_settings::{AgentProfileId, AgentSettings};
use agent_ui::{Agent, AgentPanel, AgentThreadSource, ConversationView, CreateThreadOptions, ThreadId};
use gpui::{App, Context, Entity, SharedString, Subscription, Task, WeakEntity, Window};
use markdown::Markdown;
use serde_json::Value;
use settings::Settings as _;
use std::{path::PathBuf, time::Duration};
use workspace::{MultiWorkspace, PathList, Workspace};

const THREAD_READY_TIMEOUT: Duration = Duration::from_secs(30);
pub(crate) const NOT_CONNECTED: &str = "The agent thread has not connected yet";
const NEEDS_AGENT_PANEL: &str = "Enable the Agent Panel to chat with the agent.";
/// Characters of a user message or a note the transcript keeps.
const ROW_TEXT: usize = 600;
const TOOL_LINE: usize = 80;
/// Characters of a user message kept, with the context it carried.
const USER_TEXT: usize = 64 * 1024;

/// One Zed agent thread a Studio view drives. The conversation view is
/// held, not weak: Zed's panel lets go of idle threads it is not showing,
/// and a chat must outlive that.
pub(crate) struct ChatHandle {
    pub(crate) thread_id: ThreadId,
    /// The id the agent's tools receive as their conversation.
    pub(crate) conversation: String,
    view: Entity<ConversationView>,
    pub(crate) thread: Entity<AcpThread>,
    workspace: WeakEntity<Workspace>,
}

pub(crate) struct StartRequest {
    /// The project folder the thread works in, checked for trust. `None`
    /// keeps the project's folders and skips the check, as the automation
    /// hook always did.
    pub(crate) folder: Option<PathBuf>,
    pub(crate) title: Option<SharedString>,
    /// Applied when the thread is a Zed agent thread; another agent has no
    /// profiles and gets the BKPT tools from the bridge.
    pub(crate) profile: Option<AgentProfileId>,
    pub(crate) agent: StartAgent,
}

/// Which agent a new thread talks to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StartAgent {
    /// The built-in Zed agent, whatever the panel has selected.
    Zed,
    /// The agent a new thread of the Agent Panel would use now.
    Selected,
}

/// Why a thread may not start for `folder`: it is not open in a local
/// project, or it is not trusted. The same check as Zed's BKPT actions.
pub(crate) fn trust_refusal(workspace: &Entity<Workspace>, folder: &std::path::Path, cx: &mut App) -> Option<TrustRefusal> {
    let project = workspace.read(cx).project().clone();
    match agent_ui::bkpt_folder_trust(&project, folder, cx) {
        None => Some(TrustRefusal::NotOpen),
        Some(false) => Some(TrustRefusal::Untrusted),
        Some(true) => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TrustRefusal {
    NotOpen,
    /// The engineer can trust the folders from Zed's security prompt.
    Untrusted,
}

impl TrustRefusal {
    pub(crate) fn message(self) -> &'static str {
        match self {
            Self::NotOpen => "The project folder for this graph is not open in this window.",
            Self::Untrusted => "Trust the project folders before chatting with the agent.",
        }
    }
}

fn agent_panel(workspace: &Entity<Workspace>, cx: &App) -> Result<Entity<AgentPanel>, String> {
    workspace.read(cx).panel::<AgentPanel>(cx).ok_or_else(|| NEEDS_AGENT_PANEL.to_owned())
}

/// Creates an agent thread in the agent panel's list of threads without
/// showing or focusing the panel, then waits until it has connected and
/// applies the profile to a Zed agent thread. Nothing is sent.
pub(crate) fn start(
    workspace: &Entity<Workspace>,
    request: StartRequest,
    window: &mut Window,
    cx: &mut App,
) -> Result<Task<Result<ChatHandle, String>>, String> {
    if let Some(folder) = &request.folder
        && let Some(refusal) = trust_refusal(workspace, folder, cx)
    {
        return Err(refusal.message().to_owned());
    }
    let panel = agent_panel(workspace, cx)?;
    // Another agent never uses the profile, so a missing one does not stop it.
    if request.agent == StartAgent::Zed || panel.read(cx).selected_agent(cx).is_native() {
        check_profile(request.profile.as_ref(), cx)?;
    }
    let work_dirs = request
        .folder
        .as_ref()
        .map(|folder| PathList::new(std::slice::from_ref(folder)));
    let thread_id = panel.update(cx, |panel, cx| {
        panel.create_thread_with_options(
            CreateThreadOptions {
                title: request.title.clone(),
                agent: match request.agent {
                    StartAgent::Zed => Some(Agent::NativeAgent),
                    StartAgent::Selected => None,
                },
                work_dirs,
                ..Default::default()
            },
            AgentThreadSource::AgentPanel,
            window,
            cx,
        )
    });
    let view = panel
        .read(cx)
        .conversation_view_for_id(&thread_id, cx)
        .cloned()
        .ok_or("The agent panel did not keep the new thread")?;
    let connected = connected(&view, cx);
    let workspace = workspace.downgrade();
    let profile = request.profile;
    let panel = panel.downgrade();
    Ok(window.spawn(cx, async move |cx| {
        if let Err(error) = connected.await {
            // Nothing was sent in it: it leaves the panel's list again,
            // unless the engineer has opened it there, to sign in for one.
            let removed = cx.update(|window, cx| {
                if let Some(panel) = panel.upgrade()
                    && panel.read(cx).active_thread_id(cx) != Some(thread_id)
                {
                    panel.update(cx, |panel, cx| panel.remove_thread_without_activating_draft(thread_id, window, cx));
                }
            });
            if let Err(closed) = removed {
                log::debug!("The window of an agent thread that did not connect closed: {closed}");
            }
            return Err(error);
        }
        cx.update(|_, cx| {
            let native = view.read(cx).as_native_thread(cx).is_some();
            handle_for(view, thread_id, workspace, profile.filter(|_| native), cx)
        })
        .map_err(|closed| closed.to_string())?
    }))
}

/// The thread the agent panel shows now, for the automation hooks that
/// continue whatever conversation is open there.
#[cfg(feature = "automation")]
pub(crate) fn active(
    workspace: &Entity<Workspace>,
    profile: Option<AgentProfileId>,
    cx: &mut App,
) -> Result<ChatHandle, String> {
    check_profile(profile.as_ref(), cx)?;
    let panel = agent_panel(workspace, cx)?;
    let (view, thread_id) = {
        let panel = panel.read(cx);
        let view = panel
            .active_conversation_view()
            .cloned()
            .ok_or("The agent panel is not showing an agent thread; pass new_thread")?;
        (view, panel.active_thread_id(cx).ok_or(NOT_CONNECTED)?)
    };
    handle_for(view, thread_id, workspace.downgrade(), profile, cx)
}

fn check_profile(profile: Option<&AgentProfileId>, cx: &App) -> Result<(), String> {
    match profile {
        Some(profile) if !AgentSettings::get_global(cx).profiles.contains_key(profile) => {
            Err(format!("Unknown agent profile `{}`", profile.as_str()))
        }
        _ => Ok(()),
    }
}

fn ready(view: &Entity<ConversationView>, cx: &App) -> bool {
    view.read(cx).root_thread_view().is_some()
}

/// Resolves once the conversation has its thread, from the view's own
/// notifications; the timer only bounds the wait.
fn connected(view: &Entity<ConversationView>, cx: &mut App) -> Task<Result<(), String>> {
    if ready(view, cx) {
        return Task::ready(Ok(()));
    }
    let (sender, receiver) = futures::channel::oneshot::channel::<()>();
    let mut sender = Some(sender);
    let subscription = cx.observe(view, move |view, cx| {
        if ready(&view, cx)
            && let Some(sender) = sender.take()
            && sender.send(()).is_err()
        {
            log::debug!("Nobody waits for this agent thread any more");
        }
    });
    let timeout = cx.background_executor().timer(THREAD_READY_TIMEOUT);
    cx.spawn(async move |_| {
        use futures::FutureExt as _;
        let _subscription = subscription;
        futures::select_biased! {
            result = receiver.fuse() => result.map_err(|_| "The agent thread closed before it connected".to_owned()),
            _ = timeout.fuse() => Err(format!(
                "The agent thread did not connect within {} s",
                THREAD_READY_TIMEOUT.as_secs()
            )),
        }
    })
}

pub(crate) fn handle_for(
    view: Entity<ConversationView>,
    thread_id: ThreadId,
    workspace: WeakEntity<Workspace>,
    profile: Option<AgentProfileId>,
    cx: &mut App,
) -> Result<ChatHandle, String> {
    let thread_view = view.read(cx).root_thread_view().ok_or(NOT_CONNECTED)?;
    let thread = thread_view.read(cx).thread.clone();
    let native = view.read(cx).as_native_thread(cx);
    if let Some(profile) = profile {
        // A busy thread is refused before its profile changes under it.
        if !idle(&view, &thread, cx) {
            return Err(BUSY.to_owned());
        }
        let native = native
            .as_ref()
            .ok_or("Profiles apply only to Zed agent threads; pass new_thread")?;
        // The profile selector applies a choice through the same call.
        native.update(cx, |thread, cx| thread.set_profile(profile, cx));
    }
    let conversation = match &native {
        Some(native) => native.read(cx).id().to_string(),
        None => crate::external_conversation(&thread, cx),
    };
    Ok(ChatHandle {
        thread_id,
        conversation,
        view,
        thread,
        workspace,
    })
}

impl ChatHandle {
    #[cfg(feature = "automation")]
    pub(crate) fn session_id(&self, cx: &App) -> Value {
        serde_json::to_value(self.thread.read(cx).session_id()).unwrap_or(Value::Null)
    }

    /// Whether this is a Zed agent thread, whose history Studio can follow.
    /// Reads the thread's views, so it is not for a caller one of them is
    /// updating, such as the composer while it submits.
    pub(crate) fn native(&self, cx: &App) -> bool {
        self.view.read(cx).as_native_thread(cx).is_some()
    }

    pub(crate) fn status(&self, cx: &App) -> ThreadStatus {
        self.thread.read(cx).status()
    }

    pub(crate) fn title(&self, cx: &App) -> Option<SharedString> {
        self.thread.read(cx).title()
    }

    /// The thread's last error, as Zed's panel shows it.
    pub(crate) fn error(&self, cx: &App) -> Option<String> {
        let thread_view = self.view.read(cx).root_thread_view()?;
        thread_view.read(cx).thread_error_message()
    }

    #[cfg(feature = "automation")]
    pub(crate) fn profile_and_model(&self, cx: &App) -> (Option<String>, Option<String>) {
        let native = self.view.read(cx).as_native_thread(cx);
        (
            native.as_ref().map(|thread| thread.read(cx).profile().as_str().to_owned()),
            native
                .as_ref()
                .and_then(|thread| thread.read(cx).model().map(|model| model.name.0.to_string())),
        )
    }
}

/// Sends a message as blocks through the thread's own view, the same path
/// as its message editor, so Zed's panel shows the turn as its own.
/// Returns the index of the first entry the turn adds.
pub(crate) fn send(handle: &ChatHandle, blocks: &[String], window: &mut Window, cx: &mut App) -> Result<usize, String> {
    let thread_view = handle.view.read(cx).root_thread_view().ok_or(NOT_CONNECTED)?;
    if !idle(&handle.view, &handle.thread, cx) {
        return Err(BUSY.to_owned());
    }
    if blocks.iter().all(|block| block.trim().is_empty()) {
        return Err("Type a message first".to_owned());
    }
    if let Some(native) = handle.view.read(cx).as_native_thread(cx)
        && native.read(cx).model().is_none()
    {
        return Err("No language model is configured for the Zed agent".to_owned());
    }
    let entry_index = handle.thread.read(cx).entries().len();
    let contents = blocks.iter().map(|block| block.as_str().into()).collect();
    thread_view.update(cx, |view, cx| {
        view.send_content(Task::ready(Ok(Some((contents, Vec::new())))), false, window, cx)
    });
    Ok(entry_index)
}

/// Submits `text` through the thread's own message editor, as Enter does
/// there: the graph selection, queueing behind a running turn and commands
/// all apply. For the automation hook, which otherwise skips that path.
/// The index returned is where the message lands when it goes at once: a
/// message queued behind a running turn lands later.
#[cfg(feature = "automation")]
pub(crate) fn submit(handle: &ChatHandle, text: &str, window: &mut Window, cx: &mut App) -> Result<usize, String> {
    let thread_view = handle.view.read(cx).root_thread_view().ok_or(NOT_CONNECTED)?;
    let entry_index = handle.thread.read(cx).entries().len();
    thread_view.update(cx, |view, cx| {
        let editor = view.message_editor.clone();
        editor.update(cx, |editor, cx| {
            editor.clear(window, cx);
            editor.insert_text(text, window, cx);
        });
        view.send(window, cx);
    });
    Ok(entry_index)
}

/// Stops the running turn, as the panel's stop button does.
pub(crate) fn stop(handle: &ChatHandle, cx: &mut App) -> Result<(), String> {
    let thread_view = handle.view.read(cx).root_thread_view().ok_or(NOT_CONNECTED)?;
    thread_view.update(cx, |view, cx| view.cancel_generation(cx));
    Ok(())
}

pub(crate) fn subscribe<T: 'static>(
    handle: &ChatHandle,
    cx: &mut Context<T>,
    mut callback: impl FnMut(&mut T, &AcpThreadEvent, &mut Context<T>) + 'static,
) -> Subscription {
    cx.subscribe(&handle.thread, move |this, _, event, cx| callback(this, event, cx))
}

/// Opens the same thread in Zed's agent panel.
/// It shows the conversation view this handle holds, never a second view
/// of the same thread, also after the panel let go of it while idle.
pub(crate) fn reveal(handle: &ChatHandle, window: &mut Window, cx: &mut App) -> Result<(), String> {
    let workspace = handle.workspace.upgrade().ok_or("Workspace closed")?;
    show_conversation(workspace, handle.view.clone(), window, cx)
}

/// Shows an existing thread that an agent panel holds, such as an external
/// agent's, the way `reveal` shows a System Graph chat: this window's panel
/// first, then the other windows' panels.
pub(crate) fn reveal_thread(
    workspace: &Entity<Workspace>,
    thread: &WeakEntity<AcpThread>,
    window: &mut Window,
    cx: &mut App,
) -> Result<(), String> {
    // The windows' own workspaces, not their hosts: the host that asks may be in an update.
    let others: Vec<Entity<Workspace>> = window_roots(window, cx)
        .into_iter()
        .flat_map(|(_, multi)| multi.read(cx).workspaces().cloned().collect::<Vec<_>>())
        .collect();
    let mut panel_missing = None;
    for candidate in std::iter::once(workspace.clone()).chain(others.into_iter().filter(|other| other != workspace)) {
        let panel = match agent_panel(&candidate, cx) {
            Ok(panel) => panel,
            Err(error) => {
                panel_missing.get_or_insert(error);
                continue;
            }
        };
        let view = panel.read(cx).conversation_views().into_iter().find(|view| {
            view.read(cx)
                .root_thread_view()
                .is_some_and(|root| root.read(cx).thread.entity_id() == thread.entity_id())
        });
        if let Some(view) = view {
            return show_conversation(candidate, view, window, cx);
        }
    }
    Err(panel_missing.unwrap_or_else(|| "The agent's thread is not open in any window".to_owned()))
}

/// Every window with its root. This window's root comes from `window`:
/// reading a window through its handle while it is being updated panics.
fn window_roots(window: &Window, cx: &App) -> Vec<(gpui::AnyWindowHandle, Entity<MultiWorkspace>)> {
    let current = window.window_handle();
    let here = window.root::<MultiWorkspace>().flatten().map(|root| (current, root));
    let elsewhere = cx
        .windows()
        .into_iter()
        .filter(|handle| *handle != current)
        .filter_map(|handle| Some((handle, handle.downcast::<MultiWorkspace>()?.entity(cx).ok()?)));
    here.into_iter().chain(elsewhere).collect()
}

/// Shows a conversation view in `workspace`'s agent panel, which holds it.
/// When that workspace is in another window than `window`, or is not the
/// one its window shows, its window comes to the front and shows it with
/// its own `Window`, once the update of this one is over.
fn show_conversation(workspace: Entity<Workspace>, view: Entity<ConversationView>, window: &mut Window, cx: &mut App) -> Result<(), String> {
    let panel = agent_panel(&workspace, cx)?;
    let multi = workspace.read(cx).multi_workspace().and_then(WeakEntity::upgrade);
    let home = multi.as_ref().and_then(|multi| {
        window_roots(window, cx).into_iter().find(|(_, root)| root == multi).map(|(handle, _)| handle)
    });
    let here = home.is_none_or(|home| home == window.window_handle());
    let in_front = multi.as_ref().is_none_or(|multi| multi.read(cx).workspace() == &workspace);
    if here && in_front {
        workspace.update(cx, |workspace, cx| workspace.focus_panel::<AgentPanel>(window, cx));
        panel.update(cx, |panel, cx| panel.show_conversation_view(view, true, window, cx));
        return Ok(());
    }
    // A workspace whose window is not found is shown in the one the caller drew it in.
    let home = home.unwrap_or_else(|| window.window_handle());
    cx.defer(move |cx| {
        let shown = home.update(cx, |_, window, cx| {
            window.activate_window();
            if let Some(multi) = multi {
                multi.update(cx, |multi, cx| multi.activate(workspace.clone(), None, window, cx));
            }
            workspace.update(cx, |workspace, cx| workspace.focus_panel::<AgentPanel>(window, cx));
            panel.update(cx, |panel, cx| panel.show_conversation_view(view, true, window, cx));
        });
        if let Err(error) = shown {
            log::warn!("The window holding the agent's thread closed before it was shown: {error:#}");
        }
    });
    Ok(())
}

/// A thread created for a message that was then cancelled: it leaves Zed's
/// thread list when nothing was sent in it.
pub(crate) fn discard(handle: &ChatHandle, window: &mut Window, cx: &mut App) {
    if !handle.thread.read(cx).entries().is_empty() {
        return;
    }
    let Some(workspace) = handle.workspace.upgrade() else {
        return;
    };
    let Ok(panel) = agent_panel(&workspace, cx) else {
        return;
    };
    let thread_id = handle.thread_id;
    panel.update(cx, |panel, cx| panel.remove_thread_without_activating_draft(thread_id, window, cx));
}

const BUSY: &str = "A turn is already running in this thread";

/// No turn runs and the thread view is not still reading a submission's
/// attachments, which it does before the turn starts.
fn idle(view: &Entity<ConversationView>, thread: &Entity<AcpThread>, cx: &App) -> bool {
    thread.read(cx).status() == ThreadStatus::Idle
        && view
            .read(cx)
            .root_thread_view()
            .is_none_or(|thread_view| !thread_view.read(cx).is_loading_contents)
}

/// Whether choosing an option of this kind lets the tool run.
pub(crate) fn allows(kind: &PermissionOptionKind) -> bool {
    matches!(kind, PermissionOptionKind::AllowOnce | PermissionOptionKind::AllowAlways)
}

/// The options of a pending permission, in the order the transcript row
/// shows them.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PermissionChoice {
    pub(crate) label: SharedString,
    pub(crate) allow: bool,
}

/// A tool call waiting for the engineer: what it asks, what it would do
/// (its own content, shown as literal text) and the answers.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Permission {
    pub(crate) request: SharedString,
    pub(crate) content: SharedString,
    pub(crate) choices: Vec<PermissionChoice>,
}

/// Characters of a tool call's content the permission row holds. The row
/// scrolls, so the engineer reads all of it; only content past this bound,
/// far beyond any Studio approval, is left out, and the row says so.
const PERMISSION_CONTENT: usize = 256 * 1024;

/// The tool call's content as the agent panel describes it: the approval
/// text a Studio tool wrote (a `link_add` or `edit_propose` block, as it
/// will be stored), a terminal's command, a diff's path and summary.
fn permission_content(call: &ToolCall, cx: &App) -> SharedString {
    let pieces = call.content().iter().map(|content| match content {
        ToolCallContent::ContentBlock { block, .. } => block.to_markdown(cx).to_owned(),
        ToolCallContent::Other { markdown, .. } => markdown.read(cx).source().to_string(),
        other => other.to_markdown(cx),
    });
    let command = call.raw_input.as_ref().and_then(|input| input.get("command")).and_then(Value::as_str);
    permission_text(pieces, command, PERMISSION_CONTENT).into()
}

/// The pieces joined by blank lines, or the command when there are none.
/// Text past `limit` characters is never cut silently: the end says how
/// many characters are not shown.
fn permission_text(pieces: impl Iterator<Item = String>, command: Option<&str>, limit: usize) -> String {
    let mut text = String::new();
    for piece in pieces {
        if piece.trim().is_empty() {
            continue;
        }
        if !text.is_empty() {
            text.push_str("\n\n");
        }
        text.push_str(piece.trim());
    }
    if text.is_empty()
        && let Some(command) = command
    {
        text.push_str(command);
    }
    let total = text.chars().count();
    if total <= limit {
        return text;
    }
    let kept: String = text.chars().take(limit).collect();
    format!("{kept}\n\n({} more characters are not shown)", total - limit)
}

fn permission_choices(options: &PermissionOptions) -> Vec<PermissionChoice> {
    match options {
        PermissionOptions::Flat(options) => options
            .iter()
            .map(|option| PermissionChoice {
                label: option.name.clone().into(),
                allow: allows(&option.kind),
            })
            .collect(),
        // The panel's default granularity is the last choice.
        PermissionOptions::Dropdown(choices) | PermissionOptions::DropdownWithPatterns { choices, .. } => choices
            .last()
            .map(|choice| {
                vec![
                    PermissionChoice { label: choice.allow.name.clone().into(), allow: true },
                    PermissionChoice { label: choice.deny.name.clone().into(), allow: false },
                ]
            })
            .unwrap_or_default(),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ToolMark {
    Pending,
    Running,
    Waiting,
    Done,
    Failed,
    Stopped,
}

impl ToolMark {
    fn of(status: ToolCallStatus) -> Self {
        match status {
            ToolCallStatus::Pending => Self::Pending,
            ToolCallStatus::InProgress | ToolCallStatus::Paused => Self::Running,
            ToolCallStatus::WaitingForConfirmation => Self::Waiting,
            ToolCallStatus::Completed => Self::Done,
            ToolCallStatus::Failed => Self::Failed,
            ToolCallStatus::Rejected | ToolCallStatus::Canceled => Self::Stopped,
        }
    }

    #[cfg(feature = "automation")]
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Waiting => "waiting",
            Self::Done => "done",
            Self::Failed => "failed",
            Self::Stopped => "stopped",
        }
    }
}

/// What a tool call did, for the counts line and the graph.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct ToolFacts {
    /// The file a read tool read, as the agent named it.
    pub(crate) read: Option<String>,
    /// The file an edit tool writes, named the same way.
    pub(crate) edit: Option<String>,
    pub(crate) search: bool,
}

#[derive(Clone)]
pub(crate) enum RowBody {
    User { text: SharedString, attachments: usize },
    Assistant { markdowns: Vec<Entity<Markdown>>, thinking: bool },
    Tool { line: SharedString, mark: ToolMark, facts: ToolFacts, permission: Option<Permission> },
    Note(SharedString),
}

/// One transcript row: a projection of one thread entry.
#[derive(Clone)]
pub(crate) struct TranscriptRow {
    pub(crate) entry: usize,
    pub(crate) body: RowBody,
}

fn bounded(text: &str, limit: usize) -> SharedString {
    let mut characters = text.chars();
    let kept: String = characters.by_ref().take(limit).collect();
    if characters.next().is_some() {
        format!("{kept}\u{2026}").into()
    } else {
        kept.into()
    }
}

/// The last part of a path the agent named, in either separator.
fn file_name(path: &str) -> &str {
    path.rsplit(['/', '\\']).find(|part| !part.is_empty()).unwrap_or(path)
}

/// The last segment of an occurrence path: `root/controller` is `controller`.
fn module_name(instance: &str) -> &str {
    instance.rsplit('/').next().unwrap_or(instance)
}

fn number(value: &Value) -> Option<u64> {
    value.as_u64().or_else(|| value.as_str().and_then(|text| text.trim().parse().ok()))
}

/// A tool call as one short line written for our tools, from its name and
/// raw input. Anything else keeps the title the agent gave it.
pub(crate) fn tool_line(name: Option<&str>, input: Option<&Value>, title: &str) -> String {
    let null = Value::Null;
    let input = input.unwrap_or(&null);
    let text = |key: &str| input.get(key).and_then(Value::as_str).filter(|text| !text.is_empty());
    let line = match name {
        Some("bkpt_system") => {
            let operation = text("operation").unwrap_or("query");
            if operation == "link_add" || operation == "open" || operation == "validate" {
                match text("path") {
                    Some(path) => format!("{operation} {path}"),
                    None => operation.to_owned(),
                }
            } else {
                let subjects: Vec<&str> = [text("instance"), text("peer")]
                    .into_iter()
                    .flatten()
                    .map(module_name)
                    .collect();
                if subjects.is_empty() {
                    operation.to_owned()
                } else {
                    format!("{operation} {}", subjects.join(", "))
                }
            }
        }
        Some("read_file") => {
            let file = text("path").map(file_name).unwrap_or("file");
            let start = input.get("start_line").and_then(number);
            let end = input.get("end_line").and_then(number);
            match (start, end) {
                (Some(start), Some(end)) => format!("read {file} {start} to {end}"),
                (Some(start), None) => format!("read {file} from {start}"),
                (None, Some(end)) => format!("read {file} to {end}"),
                (None, None) => format!("read {file}"),
            }
        }
        Some("grep") => format!("grep \"{}\"", text("regex").unwrap_or_default()),
        Some("find_path") => format!("find \"{}\"", text("glob").unwrap_or_default()),
        Some("search_web") => format!("search \"{}\"", text("query").unwrap_or_default()),
        Some("list_directory") => format!("list {}", text("path").unwrap_or(".")),
        Some("terminal" | "sandboxed_terminal") => {
            format!("run {}", text("command").and_then(|command| command.lines().next()).unwrap_or_default())
        }
        Some("edit_file" | "write_file") => format!("edit {}", text("path").map(file_name).unwrap_or("file")),
        Some("fetch") => format!("fetch {}", text("url").unwrap_or_default()),
        Some(other) if title.trim().is_empty() => other.to_owned(),
        _ => title.trim().to_owned(),
    };
    bounded(line.trim(), TOOL_LINE).to_string()
}

pub(crate) fn tool_facts(name: Option<&str>, input: Option<&Value>) -> ToolFacts {
    let path = || input.and_then(|input| input.get("path")).and_then(Value::as_str).map(str::to_owned);
    match name {
        Some("read_file") => ToolFacts { read: path(), ..ToolFacts::default() },
        Some("edit_file" | "write_file") => ToolFacts { edit: path(), ..ToolFacts::default() },
        Some("grep" | "find_path" | "search_web") => ToolFacts { search: true, ..ToolFacts::default() },
        _ => ToolFacts::default(),
    }
}

fn tool_name(call: &ToolCall) -> Option<&str> {
    call.tool_name.as_deref().or(call.name.as_deref())
}

/// Projects one thread entry into a transcript row. Reads only what the
/// row shows: the markdown entities are the thread's own, not copies.
pub(crate) fn row(index: usize, entry: &AgentThreadEntry, thread: &AcpThread, cx: &App) -> TranscriptRow {
    let body = match entry {
        AgentThreadEntry::UserMessage(message) => RowBody::User {
            // Whole, up to a bound: a context block the view folds away
            // follows the engineer's words.
            text: bounded(&message.content.to_markdown(cx), USER_TEXT),
            attachments: message.content.blocks().len().saturating_sub(1),
        },
        AgentThreadEntry::AssistantMessage(message) => {
            let mut markdowns = Vec::new();
            let mut thinking = false;
            for chunk in &message.chunks {
                match chunk {
                    AssistantMessageChunk::Message { block, .. } => markdowns.extend(block.markdowns().cloned()),
                    AssistantMessageChunk::Thought { .. } => thinking = true,
                }
            }
            RowBody::Assistant { markdowns, thinking }
        }
        AgentThreadEntry::ToolCall(call) => {
            let name = tool_name(call);
            let title = call.label.read(cx).source().to_owned();
            let permission = call
                .authorization_id()
                .and_then(|request| thread.permission_request(request))
                .and_then(|request| request.legacy_options())
                .map(|options| Permission {
                    request: bounded(&title, ROW_TEXT),
                    content: permission_content(call, cx),
                    choices: permission_choices(options),
                });
            RowBody::Tool {
                line: tool_line(name, call.raw_input.as_ref(), &title).into(),
                mark: ToolMark::of(call.status()),
                facts: tool_facts(name, call.raw_input.as_ref()),
                permission,
            }
        }
        other => RowBody::Note(bounded(other.to_markdown(cx).trim(), ROW_TEXT)),
    };
    TranscriptRow { entry: index, body }
}

/// The counts line under the transcript.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Counts {
    pub(crate) tool_calls: usize,
    pub(crate) files_read: usize,
    pub(crate) searches: usize,
}

impl Counts {
    pub(crate) fn of<'a>(facts: impl IntoIterator<Item = &'a ToolFacts>) -> Self {
        let mut counts = Self::default();
        for facts in facts {
            counts.tool_calls += 1;
            counts.files_read += usize::from(facts.read.is_some());
            counts.searches += usize::from(facts.search);
        }
        counts
    }

    pub(crate) fn line(&self) -> String {
        let plural = |count: usize, one: &str, many: &str| {
            if count == 1 { format!("1 {one}") } else { format!("{count} {many}") }
        };
        format!(
            "{}, {}, {}",
            plural(self.tool_calls, "tool call", "tool calls"),
            plural(self.files_read, "file read", "files read"),
            plural(self.searches, "search", "searches"),
        )
    }
}

/// Whether a file the agent read is the linked file `target`, which is
/// relative to the project folder. The agent names files from a worktree
/// root or absolutely, in either separator.
pub(crate) fn read_matches(read: &str, target: &str) -> bool {
    let read = read.replace('\\', "/");
    let target = target.trim_start_matches("./");
    if target.is_empty() {
        return false;
    }
    let (read, target) = if cfg!(windows) {
        (read.to_lowercase(), target.to_lowercase())
    } else {
        (read, target.to_owned())
    };
    read == target || read.ends_with(&format!("/{target}"))
}

#[cfg(test)]
mod permission_tests {
    use super::permission_text;

    #[test]
    fn the_whole_approval_is_shown_however_long_and_never_cut_silently() {
        let entries: Vec<String> = (1..=13)
            .map(|entry| format!("entry {entry}: Module {entry} (root/m{entry}): firmware/module_{entry}/source_file_with_a_long_name.c, implements, stated at {}", "section ".repeat(60)))
            .collect();
        let approval = entries.join("\n");
        assert!(approval.chars().count() > 4000);
        let shown = permission_text(std::iter::once(approval.clone()), None, super::PERMISSION_CONTENT);
        assert_eq!(shown, approval.trim(), "nothing the engineer approves is left out");
        for entry in 1..=13 {
            assert!(shown.contains(&format!("entry {entry}:")));
        }
        let bounded = permission_text(std::iter::once("x".repeat(30)), None, 10);
        assert!(bounded.ends_with("(20 more characters are not shown)"), "{bounded}");
        assert_eq!(permission_text(std::iter::empty(), Some("cargo test"), 10), "cargo test");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn tool_lines_are_written_for_our_tools() {
        let system = |input: Value| tool_line(Some("bkpt_system"), Some(&input), "Read Studio System Graph");
        assert_eq!(
            system(json!({"operation": "context", "instance": "root/controller", "peer": "root/panel"})),
            "context controller, panel"
        );
        assert_eq!(system(json!({"operation": "overview"})), "overview");
        assert_eq!(
            system(json!({"operation": "link_add", "instance": "root/controller", "path": "firmware/main.c"})),
            "link_add firmware/main.c"
        );
        assert_eq!(
            tool_line(Some("read_file"), Some(&json!({"path": "tank/firmware/main.c", "start_line": 100, "end_line": "136"})), "Read file"),
            "read main.c 100 to 136"
        );
        assert_eq!(tool_line(Some("read_file"), Some(&json!({"path": "C:\\tank\\main.c"})), ""), "read main.c");
        assert_eq!(tool_line(Some("grep"), Some(&json!({"regex": "uart"})), "Search"), "grep \"uart\"");
        assert_eq!(tool_line(Some("terminal"), Some(&json!({"command": "make\nmake flash"})), ""), "run make");
        assert_eq!(tool_line(Some("bkpt_bench"), None, "Measure CH1"), "Measure CH1");
        assert_eq!(tool_line(Some("bkpt_bench"), None, " "), "bkpt_bench");
        assert_eq!(tool_line(None, None, "Thinking about it"), "Thinking about it");
        let long = tool_line(Some("grep"), Some(&json!({"regex": "x".repeat(200)})), "");
        assert_eq!(long.chars().count(), TOOL_LINE + 1, "bounded, with an ellipsis");
        assert!(!long.contains('\u{2014}'));
    }

    #[test]
    fn the_counts_line_counts_calls_reads_and_searches() {
        let facts = [
            tool_facts(Some("bkpt_system"), Some(&json!({"operation": "context"}))),
            tool_facts(Some("read_file"), Some(&json!({"path": "main.c"}))),
            tool_facts(Some("grep"), Some(&json!({"regex": "uart"}))),
        ];
        assert_eq!(Counts::of(&facts).line(), "3 tool calls, 1 file read, 1 search");
        assert_eq!(Counts::of(&facts[..1]).line(), "1 tool call, 0 files read, 0 searches");
        assert_eq!(Counts::default().line(), "0 tool calls, 0 files read, 0 searches");
    }

    #[test]
    fn a_tool_that_writes_a_file_names_it() {
        for name in ["edit_file", "write_file"] {
            let facts = tool_facts(Some(name), Some(&json!({"path": "tank/main.c"})));
            assert_eq!(facts, ToolFacts { edit: Some("tank/main.c".to_owned()), ..ToolFacts::default() }, "{name}");
        }
    }

    #[test]
    fn a_read_matches_a_linked_file_by_whole_path_segments() {
        assert!(read_matches("tankguard/firmware/main.c", "firmware/main.c"));
        assert!(read_matches("C:\\work\\tankguard\\firmware\\main.c", "firmware/main.c"));
        assert!(read_matches("firmware/main.c", "./firmware/main.c"));
        assert!(!read_matches("tankguard/firmware/domain.c", "main.c"));
        assert!(!read_matches("tankguard/firmware/main.c", ""));
    }

    #[test]
    fn permission_choices_follow_the_option_order() {
        assert!(bounded("short", 10) == "short");
        assert_eq!(bounded("abcdef", 3), "abc\u{2026}");
        assert!(allows(&PermissionOptionKind::AllowOnce));
        assert!(allows(&PermissionOptionKind::AllowAlways));
        assert!(!allows(&PermissionOptionKind::RejectOnce));
        assert!(!allows(&PermissionOptionKind::RejectAlways));
    }
}
