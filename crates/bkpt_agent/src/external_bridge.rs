// SPDX-License-Identifier: GPL-3.0-or-later
//! Serves the native BKPT tools to external agents over MCP. Every external
//! session in a local project gets a stdio relay (this binary started with
//! `--bkpt-mcp-relay`) that connects to one app-wide socket.
use crate::{
    DebugTool, TurnOwner, agent_conversation_ended, agent_turn_stopped,
    bench_tool::BenchTool, firmware_tool::FirmwareTool, setup_tool::SetupTool,
    system_tool::SystemTool, viewalyzer_tool::ViewAlyzerTool, views_tool::ViewsTool,
};
use acp_thread::{
    AcpThread, AcpThreadEvent, RequestPermissionOutcome, SelectedPermissionOutcome, ThreadStatus,
};
use bkpt_host::{ExternalAgentChat, ExternalAgentState};
use agent::{
    AgentTool, AgentToolOutput, AnyAgentTool, ThreadEvent, ToolCallAuthorization,
    ToolCallEventStream, ToolInput,
};
use agent_client_protocol::v2::schema as acp;
use agent_servers::{SessionMcpBinding, SessionMcpProvider, SessionMcpServer};
use anyhow::Context as _;
use context_server::types::{
    CallToolParams, CallToolResponse, Implementation, InitializeResponse, LATEST_PROTOCOL_VERSION,
    ListToolsResponse, ProtocolVersion, ServerCapabilities, Tool, ToolResponseContent,
    ToolsCapabilities, VERSION_2024_11_05, VERSION_2025_03_26, VERSION_2025_06_18,
};
use fs::Fs;
use futures::{
    AsyncBufReadExt as _, AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _,
    FutureExt as _, SinkExt as _, StreamExt as _,
    channel::{mpsc, oneshot},
    io::BufReader,
    select_biased,
};
use gpui::{App, AppContext as _, Entity, EntityId, Subscription, Task, WeakEntity};
use language_model::LanguageModelToolResultContent;
use net::async_net::{UnixListener, UnixStream};
use project::{Project, trusted_worktrees::TrustedWorktrees};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    any::Any,
    cell::{Cell, OnceCell, RefCell},
    collections::HashMap,
    path::PathBuf,
    rc::{Rc, Weak},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

const RELAY_FLAG: &str = "--bkpt-mcp-relay";
const SESSION_VARIABLE: &str = "BKPT_MCP_SESSION";
const SERVER_NAME: &str = "bkpt";
const SKILL_TOOL: &str = "bkpt_skill";
const RESTRICTED_MESSAGE: &str = "workspace has become restricted";
const TOOL_NAMES: [&str; 7] = [
    SystemTool::NAME,
    SetupTool::NAME,
    FirmwareTool::NAME,
    BenchTool::NAME,
    ViewAlyzerTool::NAME,
    ViewsTool::NAME,
    DebugTool::NAME,
];
const KNOWN_PROTOCOL_VERSIONS: [&str; 4] = [
    VERSION_2024_11_05,
    VERSION_2025_03_26,
    VERSION_2025_06_18,
    LATEST_PROTOCOL_VERSION,
];
/// Requests and replies are small JSON; a longer line closes the connection.
const LINE_LIMIT: usize = 1024 * 1024;
const HELLO_DEADLINE: Duration = Duration::from_secs(10);
const QUEUE_CAPACITY: usize = 64;
const SLOW_CALL: Duration = Duration::from_secs(30);
const MAX_CALLS: usize = 32;

pub(crate) fn init(cx: &mut App) {
    let bridge = Bridge::new(Box::new(StudioHost), cx);
    cx.set_global(SessionMcpProvider(Rc::new({
        let bridge = bridge.clone();
        move |project: &Entity<Project>, cx: &mut App| bridge.provide(project, cx)
    })));
    let listening = cx.background_spawn(async move {
        let directory = tempfile::Builder::new()
            .prefix("bkpt-mcp")
            .tempdir()
            .context("creating a directory for the BKPT MCP socket")?;
        let socket_path = directory.path().join("mcp.sock");
        let listener = UnixListener::bind(&socket_path).with_context(|| {
            format!("binding the BKPT MCP socket at {}", socket_path.display())
        })?;
        anyhow::Ok((directory, socket_path, listener))
    });
    let accepting = cx.spawn({
        let bridge = bridge.clone();
        async move |cx| {
            let (directory, socket_path, listener) = match listening.await {
                Ok(listening) => listening,
                Err(error) => {
                    log::error!("BKPT tools are unavailable to external agents: {error:#}");
                    return;
                }
            };
            bridge.socket_path.replace(Some(socket_path));
            bridge.socket_directory.replace(Some(directory));
            loop {
                match listener.accept().await {
                    Ok((stream, _)) => cx.update(|cx| serve_connection(stream, bridge.clone(), cx)),
                    Err(error) => {
                        log::error!("The BKPT MCP socket stopped accepting relays: {error}");
                        break;
                    }
                }
            }
            bridge.socket_path.replace(None);
        }
    });
    bridge.accepting.replace(Some(accepting));
    cx.on_app_quit(move |_| {
        bridge.socket_path.replace(None);
        let accepting = bridge.accepting.take();
        let directory = bridge.socket_directory.take();
        async move {
            drop(accepting);
            if let Some(directory) = directory {
                let path = directory.path().to_path_buf();
                if let Err(error) = directory.close() {
                    log::warn!(
                        "Could not remove the BKPT MCP socket directory {}: {error}",
                        path.display()
                    );
                }
            }
        }
    })
    .detach();
}

/// Studio state the bridge consults; tests substitute their own.
trait BridgeHost {
    fn restricted(&self, project: &WeakEntity<Project>, cx: &App) -> bool;
    fn turn_stopped(&self, project: EntityId, conversation: &str, cx: &mut App);
    fn conversation_ended(&self, project: EntityId, conversation: String, cx: &mut App);
    /// Whether `conversation` holds control of the project's debug session.
    fn drives(&self, project: EntityId, conversation: &str, cx: &App) -> bool;
    /// Replaces the project's external agent badges; false if nothing shows them.
    fn publish_chats(&self, project: EntityId, chats: Vec<ExternalAgentChat>, cx: &mut App) -> bool;
}

struct StudioHost;

impl BridgeHost for StudioHost {
    fn restricted(&self, project: &WeakEntity<Project>, cx: &App) -> bool {
        project.upgrade().is_some_and(|project| {
            TrustedWorktrees::has_restricted_worktrees(&project.read(cx).worktree_store(), cx)
        })
    }

    fn turn_stopped(&self, project: EntityId, conversation: &str, cx: &mut App) {
        agent_turn_stopped(project, conversation, cx);
    }

    fn conversation_ended(&self, project: EntityId, conversation: String, cx: &mut App) {
        agent_conversation_ended(project, conversation, cx);
    }

    fn drives(&self, project: EntityId, conversation: &str, cx: &App) -> bool {
        bkpt_host::debug_runtime_for_project(project, cx)
            .is_ok_and(|runtime| runtime.snapshots().borrow().control.driven_by(conversation))
    }

    fn publish_chats(&self, project: EntityId, chats: Vec<ExternalAgentChat>, cx: &mut App) -> bool {
        bkpt_host::agent_external_chats(project, chats, cx)
    }
}

struct Bridge {
    host: Box<dyn BridgeHost>,
    socket_path: RefCell<Option<PathBuf>>,
    socket_directory: RefCell<Option<tempfile::TempDir>>,
    accepting: RefCell<Option<Task<()>>>,
    sessions: RefCell<HashMap<String, Session>>,
    /// Session guards report their end here, because `Drop` has no `App`.
    ended: mpsc::UnboundedSender<String>,
    skills: OnceCell<Vec<BridgeSkill>>,
    tools: OnceCell<Vec<ListedTool>>,
    /// What each project's debugger was last given, so a badge is pushed
    /// only when it changes.
    published: RefCell<HashMap<EntityId, Vec<PillSignature>>>,
    next_pill: Cell<u64>,
}

/// The parts of an external badge whose change is worth a push.
#[derive(Clone, PartialEq)]
struct PillSignature {
    key: String,
    label: String,
    title: Option<gpui::SharedString>,
    state: ExternalAgentState,
    calls_started: u64,
}

struct Session {
    project: WeakEntity<Project>,
    /// The live relay's reply queue; a session has at most one relay.
    relay: Option<mpsc::Sender<String>>,
    bound: Option<BoundSession>,
    calls: HashMap<String, InFlightCall>,
    calls_started: u64,
    /// Where the session's badge sits among the project's, from its first BKPT call.
    pill_order: Option<u64>,
    /// The thread's `cancel_requests` the bridge has acted on.
    cancels_seen: u64,
    /// A cancel already stopped the turn before the agent reported it.
    stopped_for_cancel: bool,
}

impl Session {
    fn conversation(&self) -> &str {
        self.bound
            .as_ref()
            .map_or("an unbound session", |bound| bound.conversation.as_str())
    }
}

struct BoundSession {
    thread: WeakEntity<AcpThread>,
    thread_id: EntityId,
    project: EntityId,
    conversation: String,
    label: String,
    fs: Option<Arc<dyn Fs>>,
    tools: HashMap<&'static str, Arc<dyn AnyAgentTool>>,
}

/// What `bind` needs from the session's thread.
struct BindTarget {
    thread: WeakEntity<AcpThread>,
    thread_id: EntityId,
    agent: String,
    /// The agent's display name.
    label: String,
    session_id: String,
    project: WeakEntity<Project>,
    project_id: EntityId,
    fs: Option<Arc<dyn Fs>>,
}

struct BridgeSkill {
    name: String,
    description: String,
    body: &'static str,
}

struct ListedTool {
    tool: Tool,
    allow_in_restricted_mode: bool,
}

impl Bridge {
    fn new(host: Box<dyn BridgeHost>, cx: &mut App) -> Rc<Self> {
        let (ended, mut ended_rx) = mpsc::unbounded::<String>();
        let bridge = Rc::new(Self {
            host,
            socket_path: RefCell::default(),
            socket_directory: RefCell::default(),
            accepting: RefCell::default(),
            sessions: RefCell::default(),
            ended,
            skills: OnceCell::new(),
            tools: OnceCell::new(),
            published: RefCell::default(),
            next_pill: Cell::new(0),
        });
        let weak = Rc::downgrade(&bridge);
        cx.spawn(async move |cx| {
            while let Some(token) = ended_rx.next().await {
                let Some(bridge) = weak.upgrade() else {
                    break;
                };
                cx.update(|cx| bridge.end_session(&token, cx));
            }
        })
        .detach();
        bridge
    }

    fn provide(self: &Rc<Self>, project: &Entity<Project>, cx: &App) -> Option<SessionMcpServer> {
        if !project.read(cx).is_local() {
            return None;
        }
        let Some(socket_path) = self.socket_path.borrow().clone() else {
            log::warn!(
                "An external agent session started without BKPT tools: the BKPT MCP socket is not ready"
            );
            return None;
        };
        let command = match std::env::current_exe() {
            Ok(command) => command,
            Err(error) => {
                log::error!("Cannot hand BKPT tools to an external agent: {error}");
                return None;
            }
        };
        let token = uuid::Uuid::new_v4().to_string();
        self.sessions.borrow_mut().insert(
            token.clone(),
            Session {
                project: project.downgrade(),
                relay: None,
                bound: None,
                calls: HashMap::new(),
                calls_started: 0,
                pill_order: None,
                cancels_seen: 0,
                stopped_for_cancel: false,
            },
        );
        Some(SessionMcpServer {
            name: SERVER_NAME.into(),
            command,
            args: vec![
                RELAY_FLAG.into(),
                socket_path.to_string_lossy().into_owned(),
            ],
            env: vec![(SESSION_VARIABLE.into(), token.clone())],
            binding: Box::new(Binding {
                bridge: Rc::downgrade(self),
                token: Some(token),
            }),
        })
    }

    /// Gives the session its tools under a conversation id Studio controls:
    /// the agent and its session id, so a reopened session keeps its id, made
    /// unique when another live session already holds that id.
    fn bind_session(&self, token: &str, target: BindTarget) -> Option<String> {
        let mut sessions = self.sessions.borrow_mut();
        if !sessions.contains_key(token) {
            return None;
        }
        let preferred = bkpt_host::external_conversation_base(&target.agent, &target.session_id);
        let taken = sessions.iter().any(|(other, session)| {
            other != token
                && session.bound.as_ref().is_some_and(|bound| {
                    bound.conversation == preferred && bound.thread_id != target.thread_id
                })
        });
        let conversation = if taken {
            format!("{preferred}#{}", target.thread_id.as_u64())
        } else {
            preferred
        };
        let tools = session_tools(
            target.project_id,
            target.project,
            &conversation,
            target.thread.clone(),
        );
        log::info!("BKPT MCP: session bound as {conversation}");
        let session = sessions.get_mut(token)?;
        session.bound = Some(BoundSession {
            thread: target.thread,
            thread_id: target.thread_id,
            project: target.project_id,
            conversation: conversation.clone(),
            label: target.label,
            fs: target.fs,
            tools,
        });
        Some(conversation)
    }

    /// Ends the session's authority once: its token, its calls and its conversation.
    fn end_session(&self, token: &str, cx: &mut App) {
        let Some(session) = self.sessions.borrow_mut().remove(token) else {
            return;
        };
        let conversation = session.conversation().to_owned();
        log::info!(
            "BKPT MCP: session {conversation} ended with {} calls in flight",
            session.calls.len()
        );
        for (_, call) in session.calls {
            cancel_call(
                call,
                &conversation,
                CancelReason::SessionEnded,
                session.relay.as_ref(),
                cx,
            );
        }
        if let Some(bound) = session.bound {
            bkpt_host::register_external_conversation(bound.thread_id, None, cx);
            self.host
                .conversation_ended(bound.project, bound.conversation, cx);
            self.refresh_pills(bound.project, cx);
        }
    }

    /// The engineer pressed Stop (or a takeover cancelled the turn): every
    /// call in flight now ends, whatever the agent reports later.
    fn observe_cancels(&self, token: &str, cancel_requests: u64, cx: &mut App) {
        let advanced = {
            let mut sessions = self.sessions.borrow_mut();
            let Some(session) = sessions.get_mut(token) else {
                return;
            };
            if cancel_requests <= session.cancels_seen {
                false
            } else {
                session.cancels_seen = cancel_requests;
                session.stopped_for_cancel = true;
                log::info!(
                    "BKPT MCP: {} was stopped with {} calls in flight",
                    session.conversation(),
                    session.calls.len()
                );
                true
            }
        };
        if advanced {
            self.stop_turn(token, None, cx);
        }
    }

    /// A v2 agent reports Idle without a reason while a prompt is still
    /// running, and a late cancelled report can arrive after the next turn
    /// started, so a reported stop never ends calls. Only the engineer's
    /// cancel does (`observe_cancels`).
    fn turn_ended(&self, token: &str, stop_reason: Option<&acp::StopReason>, cx: &mut App) {
        let stopped_for_cancel = {
            let mut sessions = self.sessions.borrow_mut();
            let Some(session) = sessions.get_mut(token) else {
                return;
            };
            if session.calls.is_empty() {
                log::debug!(
                    "BKPT MCP: {} reported a stop ({stop_reason:?})",
                    session.conversation()
                );
            } else {
                log::info!(
                    "BKPT MCP: {} reported a stop ({stop_reason:?}) with {} calls in flight",
                    session.conversation(),
                    session.calls.len()
                );
            }
            std::mem::take(&mut session.stopped_for_cancel)
        };
        if matches!(stop_reason, Some(acp::StopReason::Cancelled)) && !stopped_for_cancel {
            let bound = self.sessions.borrow().get(token).and_then(|session| {
                session
                    .bound
                    .as_ref()
                    .map(|bound| (bound.project, bound.conversation.clone()))
            });
            if let Some((project, conversation)) = bound {
                self.host.turn_stopped(project, &conversation, cx);
            }
        }
        self.refresh_session_pills(token, cx);
    }

    /// The engineer approved a prompt after the workspace became restricted:
    /// the approval is not passed on.
    fn end_restricted_call(&self, token: &str, key: &str, cx: &mut App) {
        let Some(call) = self.take_call(token, key) else {
            return;
        };
        let (relay, conversation) = self
            .sessions
            .borrow()
            .get(token)
            .map(|session| (session.relay.clone(), session.conversation().to_owned()))
            .unwrap_or_default();
        cancel_call(call, &conversation, CancelReason::Restricted, relay.as_ref(), cx);
        self.refresh_session_pills(token, cx);
    }

    /// The thread's own cancel path cancels an open card before the agent
    /// reports anything; the call behind it stops at once.
    fn settle_cancelled_cards(&self, token: &str, cx: &mut App) {
        let cancelled = {
            let app: &App = cx;
            let sessions = self.sessions.borrow();
            let Some(session) = sessions.get(token) else {
                return;
            };
            session
                .calls
                .iter()
                .filter(|(_, call)| call.card.cancelled_in_thread(app))
                .map(|(key, _)| key.clone())
                .collect::<Vec<_>>()
        };
        if !cancelled.is_empty() {
            self.stop_turn(token, Some(cancelled), cx);
        }
    }

    /// The engineer stopped the turn: the named calls (or all) end with an
    /// error reply and control goes back to the engineer, as natively.
    fn stop_turn(&self, token: &str, keys: Option<Vec<String>>, cx: &mut App) {
        let (calls, relay, bound) = {
            let mut sessions = self.sessions.borrow_mut();
            let Some(session) = sessions.get_mut(token) else {
                return;
            };
            let calls = match keys {
                None => session.calls.drain().map(|(_, call)| call).collect(),
                Some(keys) => keys
                    .iter()
                    .filter_map(|key| session.calls.remove(key))
                    .collect::<Vec<_>>(),
            };
            (
                calls,
                session.relay.clone(),
                session
                    .bound
                    .as_ref()
                    .map(|bound| (bound.project, bound.conversation.clone())),
            )
        };
        let conversation = bound
            .as_ref()
            .map_or("an unbound session", |(_, conversation)| conversation.as_str());
        for call in calls {
            cancel_call(
                call,
                conversation,
                CancelReason::TurnStopped,
                relay.as_ref(),
                cx,
            );
        }
        if let Some((project, conversation)) = bound {
            self.host.turn_stopped(project, &conversation, cx);
            self.refresh_pills(project, cx);
        }
    }

    fn refresh_session_pills(&self, token: &str, cx: &mut App) {
        let project = self
            .sessions
            .borrow()
            .get(token)
            .and_then(|session| session.bound.as_ref().map(|bound| bound.project));
        if let Some(project) = project {
            self.refresh_pills(project, cx);
        }
    }

    /// Gives the project's debugger the badges of its external sessions that
    /// used a BKPT tool, only when one of them changed.
    fn refresh_pills(&self, project: EntityId, cx: &mut App) {
        let mut chats = {
            let app: &App = cx;
            let sessions = self.sessions.borrow();
            sessions
                .values()
                .filter_map(|session| {
                    let order = session.pill_order?;
                    let bound = session.bound.as_ref().filter(|bound| bound.project == project)?;
                    let thread = bound.thread.upgrade();
                    let waiting = session.calls.values().any(|call| call.card.awaiting(app));
                    let generating = !session.calls.is_empty()
                        || (thread.as_ref().is_some_and(|thread| {
                            thread.read(app).status() == ThreadStatus::Generating
                        }) && self.host.drives(project, &bound.conversation, app));
                    let state = if waiting {
                        ExternalAgentState::Waiting
                    } else if generating {
                        ExternalAgentState::Generating
                    } else {
                        ExternalAgentState::Idle
                    };
                    Some((
                        order,
                        ExternalAgentChat {
                            key: bound.conversation.clone(),
                            label: bound.label.clone(),
                            title: thread.and_then(|thread| thread.read(app).title()),
                            state,
                            calls_started: session.calls_started,
                            thread: bound.thread.clone(),
                        },
                    ))
                })
                .collect::<Vec<_>>()
        };
        chats.sort_by_key(|(order, _)| *order);
        let chats = chats.into_iter().map(|(_, chat)| chat).collect::<Vec<_>>();
        let signature = chats
            .iter()
            .map(|chat| PillSignature {
                key: chat.key.clone(),
                label: chat.label.clone(),
                title: chat.title.clone(),
                state: chat.state,
                calls_started: chat.calls_started,
            })
            .collect::<Vec<_>>();
        let unchanged = self
            .published
            .borrow()
            .get(&project)
            .map_or(signature.is_empty(), |published| *published == signature);
        if unchanged {
            return;
        }
        let delivered = self.host.publish_chats(project, chats, cx);
        let live = self.sessions.borrow().values().any(|session| {
            session
                .bound
                .as_ref()
                .is_some_and(|bound| bound.project == project)
        });
        if delivered && live {
            self.published.borrow_mut().insert(project, signature);
        } else {
            self.published.borrow_mut().remove(&project);
        }
    }

    fn take_call(&self, token: &str, key: &str) -> Option<InFlightCall> {
        self.sessions
            .borrow_mut()
            .get_mut(token)?
            .calls
            .remove(key)
    }

    fn take_calls(&self, token: &str) -> (Vec<InFlightCall>, String) {
        self.sessions
            .borrow_mut()
            .get_mut(token)
            .map(|session| {
                (
                    session.calls.drain().map(|(_, call)| call).collect(),
                    session.conversation().to_owned(),
                )
            })
            .unwrap_or_default()
    }

    fn conversation(&self, token: &str) -> String {
        self.sessions
            .borrow()
            .get(token)
            .map(|session| session.conversation().to_owned())
            .unwrap_or_default()
    }

    fn restricted(&self, token: &str, cx: &App) -> bool {
        let project = self
            .sessions
            .borrow()
            .get(token)
            .map(|session| session.project.clone());
        project.is_some_and(|project| self.host.restricted(&project, cx))
    }

    fn skills(&self) -> &[BridgeSkill] {
        self.skills.get_or_init(|| {
            agent_skills::builtin_skills()
                .into_iter()
                .filter(|skill| {
                    !skill.disable_model_invocation
                        && (skill.name.starts_with("bkpt-")
                            || matches!(
                                skill.name.as_str(),
                                "firmware-architecture" | "software-architecture"
                            ))
                })
                .filter_map(|skill| {
                    Some(BridgeSkill {
                        body: skill.embedded_body?,
                        name: skill.name,
                        description: skill.description,
                    })
                })
                .collect()
        })
    }

    fn instructions(&self) -> String {
        let mut text = String::from(
            "These are the BKPT Studio tools for the project open in Studio. Studio owns the \
             probe and the debug session: never start a second debugger, GDB or Toolkit CLI \
             against a probe Studio is using. Before using a bkpt_* tool for a task, load the \
             matching skill with the bkpt_skill tool. Skills:",
        );
        for skill in self.skills() {
            text.push_str(&format!("\n- {}: {}", skill.name, skill.description));
        }
        text
    }

    fn load_skill(&self, arguments: &Value) -> Result<String, String> {
        let name = arguments
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default();
        self.skills()
            .iter()
            .find(|skill| skill.name == name)
            .map(|skill| skill.body.to_owned())
            .ok_or_else(|| {
                let names = self
                    .skills()
                    .iter()
                    .map(|skill| skill.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("Unknown skill {name:?}. Valid names: {names}")
            })
    }

    fn listed_tools(&self) -> &[ListedTool] {
        self.tools.get_or_init(|| {
            vec![
                listed_tool::<SystemTool>(),
                listed_tool::<SetupTool>(),
                listed_tool::<FirmwareTool>(),
                listed_tool::<BenchTool>(),
                listed_tool::<ViewAlyzerTool>(),
                listed_tool::<ViewsTool>(),
                listed_tool::<DebugTool>(),
                ListedTool {
                    tool: Tool {
                        name: SKILL_TOOL.into(),
                        title: None,
                        description: Some(
                            "Returns the full text of a built-in BKPT skill. Load the matching \
                             skill before using a bkpt_* tool for a task."
                                .into(),
                        ),
                        input_schema: json!({
                            "type": "object",
                            "properties": {
                                "name": {
                                    "type": "string",
                                    "description": "Skill name from the server instructions, for example bkpt-debug"
                                }
                            },
                            "required": ["name"]
                        }),
                        output_schema: None,
                        annotations: None,
                    },
                    allow_in_restricted_mode: true,
                },
            ]
        })
    }

    /// Tools a restricted workspace may not use are left out, as the native
    /// agent leaves them out of its request.
    fn tool_listing(&self, token: &str, cx: &App) -> Result<Value, String> {
        let restricted = self.restricted(token, cx);
        to_value(ListToolsResponse {
            tools: self
                .listed_tools()
                .iter()
                .filter(|listed| !restricted || listed.allow_in_restricted_mode)
                .map(|listed| listed.tool.clone())
                .collect(),
            next_cursor: None,
            meta: None,
        })
    }
}

fn listed_tool<T: AgentTool>() -> ListedTool {
    let mut input_schema = T::input_schema().to_value();
    language_model::tool_schema::normalize_tool_schema(&mut input_schema);
    ListedTool {
        tool: Tool {
            name: T::NAME.into(),
            title: None,
            description: Some(T::description().to_string()),
            input_schema,
            output_schema: None,
            annotations: None,
        },
        allow_in_restricted_mode: T::allow_in_restricted_mode(),
    }
}

/// The same tool structs the native agent gets, owned by this conversation.
fn session_tools(
    project: EntityId,
    project_entity: WeakEntity<Project>,
    conversation: &str,
    thread: WeakEntity<AcpThread>,
) -> HashMap<&'static str, Arc<dyn AnyAgentTool>> {
    HashMap::from([
        (
            SystemTool::NAME,
            SystemTool {
                project,
                conversation: conversation.to_owned(),
            }
            .erase(),
        ),
        (SetupTool::NAME, SetupTool { project }.erase()),
        (
            FirmwareTool::NAME,
            FirmwareTool {
                project: project_entity,
            }
            .erase(),
        ),
        (
            BenchTool::NAME,
            BenchTool::new(project, conversation.to_owned()).erase(),
        ),
        (ViewAlyzerTool::NAME, ViewAlyzerTool::new(project).erase()),
        (ViewsTool::NAME, ViewsTool::new(project).erase()),
        (
            DebugTool::NAME,
            DebugTool {
                project,
                conversation: conversation.to_owned(),
                thread: TurnOwner::External(thread),
                monitor: RefCell::new(None),
            }
            .erase(),
        ),
    ])
}

struct Binding {
    bridge: Weak<Bridge>,
    token: Option<String>,
}

impl SessionMcpBinding for Binding {
    fn bind(mut self: Box<Self>, thread: &Entity<AcpThread>, cx: &mut App) -> Box<dyn Any> {
        let (Some(bridge), Some(token)) = (self.bridge.upgrade(), self.token.take()) else {
            return Box::new(());
        };
        let target = {
            let state = thread.read(cx);
            let project = state.project();
            BindTarget {
                thread: thread.downgrade(),
                thread_id: thread.entity_id(),
                agent: state.connection().agent_id().0.to_string(),
                label: project
                    .read(cx)
                    .agent_server_store()
                    .read(cx)
                    .agent_display_name(&state.connection().agent_id())
                    .unwrap_or_else(|| state.connection().agent_id().0)
                    .to_string(),
                session_id: state.session_id().to_string(),
                project: project.downgrade(),
                project_id: project.entity_id(),
                fs: Some(project.read(cx).fs().clone()),
            }
        };
        if let Some(conversation) = bridge.bind_session(&token, target) {
            bkpt_host::register_external_conversation(thread.entity_id(), Some(conversation), cx);
        }
        let cancel_requests = thread.read(cx).cancel_requests();
        if let Some(session) = bridge.sessions.borrow_mut().get_mut(&token) {
            session.cancels_seen = cancel_requests;
        }
        let subscriptions = vec![
            cx.subscribe(thread, {
                let bridge = Rc::downgrade(&bridge);
                let token = token.clone();
                move |thread, event, cx| {
                    let Some(bridge) = bridge.upgrade() else {
                        return;
                    };
                    let cancel_requests = thread.read(cx).cancel_requests();
                    bridge.observe_cancels(&token, cancel_requests, cx);
                    match event {
                        AcpThreadEvent::ConnectionLost => bridge.end_session(&token, cx),
                        AcpThreadEvent::Stopped { stop_reason, .. } => {
                            bridge.turn_ended(&token, stop_reason.as_ref(), cx)
                        }
                        AcpThreadEvent::EntryUpdated(_) => bridge.settle_cancelled_cards(&token, cx),
                        AcpThreadEvent::StatusChanged
                        | AcpThreadEvent::TitleUpdated
                        | AcpThreadEvent::ToolAuthorizationRequested(_)
                        | AcpThreadEvent::ToolAuthorizationReceived(_) => {
                            bridge.refresh_session_pills(&token, cx)
                        }
                        _ => {}
                    }
                }
            }),
            cx.observe_release(thread, {
                let bridge = Rc::downgrade(&bridge);
                let token = token.clone();
                move |_, cx| {
                    if let Some(bridge) = bridge.upgrade() {
                        bridge.end_session(&token, cx);
                    }
                }
            }),
        ];
        Box::new(SessionGuard {
            ended: bridge.ended.clone(),
            token,
            _subscriptions: subscriptions,
        })
    }
}

impl Drop for Binding {
    fn drop(&mut self) {
        if let (Some(token), Some(bridge)) = (self.token.take(), self.bridge.upgrade()) {
            bridge.sessions.borrow_mut().remove(&token);
        }
    }
}

/// Held by agent_servers with its record of the session; the session's
/// authority ends when the record is removed or closed.
struct SessionGuard {
    ended: mpsc::UnboundedSender<String>,
    token: String,
    _subscriptions: Vec<Subscription>,
}

impl Drop for SessionGuard {
    fn drop(&mut self) {
        if self
            .ended
            .unbounded_send(std::mem::take(&mut self.token))
            .is_err()
        {
            log::debug!("The BKPT MCP bridge ended before an agent session closed");
        }
    }
}

fn serve_connection(stream: UnixStream, bridge: Rc<Bridge>, cx: &mut App) {
    let (read, write) = stream.split();
    serve_streams(read, write, bridge, cx);
}

fn serve_streams(
    read: impl AsyncRead + Unpin + Send + 'static,
    write: impl AsyncWrite + Unpin + Send + 'static,
    bridge: Rc<Bridge>,
    cx: &mut App,
) {
    let (incoming_tx, mut incoming_rx) = mpsc::channel::<Value>(QUEUE_CAPACITY);
    let (outgoing_tx, outgoing_rx) = mpsc::channel::<String>(QUEUE_CAPACITY);
    let (stop_tx, stop_rx) = oneshot::channel::<()>();
    let relay_ended = Arc::new(AtomicBool::new(false));
    cx.background_spawn(relay_lines(
        read,
        write,
        incoming_tx,
        outgoing_tx.clone(),
        outgoing_rx,
        stop_rx,
        relay_ended.clone(),
    ))
    .detach();
    let deadline = cx.background_executor().timer(HELLO_DEADLINE);
    cx.spawn(async move |cx| {
        let _stop_relay_when_done = stop_tx;
        let hello = {
            let mut deadline = deadline.fuse();
            let mut first = incoming_rx.next().fuse();
            select_biased! {
                hello = first => hello,
                _ = deadline => None,
            }
        };
        let Some(hello) = hello else {
            log::warn!("A BKPT MCP relay closed or stayed silent before naming its session");
            return;
        };
        let Some(mut connection) = Connection::accept(bridge, &hello, outgoing_tx) else {
            log::warn!("Refused a BKPT MCP relay for an unknown or already connected session");
            return;
        };
        while let Some(message) = incoming_rx.next().await {
            // Requests read before the relay ended could never be answered.
            if relay_ended.load(Ordering::SeqCst) {
                break;
            }
            cx.update(|cx| connection.handle_message(message, cx));
            if connection.closed {
                break;
            }
        }
        cx.update(|cx| connection.close(cx));
    })
    .detach();
}

/// Reading and writing run as separate loops, so a reply never interrupts a
/// request that is still arriving. When either ends the connection is over:
/// a request read after the writer failed could never be answered.
async fn relay_lines(
    reader: impl AsyncRead + Unpin,
    writer: impl AsyncWrite + Unpin,
    incoming: mpsc::Sender<Value>,
    replies: mpsc::Sender<String>,
    outgoing: mpsc::Receiver<String>,
    stop: oneshot::Receiver<()>,
    ended: Arc<AtomicBool>,
) {
    let reading = read_requests(reader, incoming, replies).fuse();
    let writing = write_replies(outgoing, writer).fuse();
    let mut stop = stop.fuse();
    futures::pin_mut!(reading, writing);
    select_biased! {
        read = reading => {
            if let Err(error) = read {
                log::warn!("Closed a BKPT MCP relay: {error:#}");
            }
        }
        write = writing => {
            if let Err(error) = write {
                log::info!("Closed a BKPT MCP relay that stopped taking replies: {error:#}");
            }
        }
        _ = stop => {}
    }
    ended.store(true, Ordering::SeqCst);
}

async fn read_requests(
    reader: impl AsyncRead + Unpin,
    mut incoming: mpsc::Sender<Value>,
    mut replies: mpsc::Sender<String>,
) -> anyhow::Result<()> {
    let mut reader = BufReader::new(reader);
    let mut line = Vec::new();
    loop {
        line.clear();
        if !read_bounded_line(&mut reader, &mut line, LINE_LIMIT).await? {
            return Ok(());
        }
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        match serde_json::from_slice::<Value>(&line) {
            Ok(message) => {
                if incoming.send(message).await.is_err() {
                    return Ok(());
                }
            }
            Err(error) => {
                let reply = json!({
                    "jsonrpc": "2.0",
                    "id": null,
                    "error": {"code": -32700, "message": format!("Parse error: {error}")},
                });
                if replies.send(reply.to_string()).await.is_err() {
                    return Ok(());
                }
            }
        }
    }
}

/// Reads one line without its newline into `line`; false at the end of input.
async fn read_bounded_line(
    reader: &mut BufReader<impl AsyncRead + Unpin>,
    line: &mut Vec<u8>,
    limit: usize,
) -> anyhow::Result<bool> {
    loop {
        let (used, complete) = {
            let available = reader.fill_buf().await?;
            if available.is_empty() {
                return Ok(!line.is_empty());
            }
            let (chunk, complete) = match available.iter().position(|byte| *byte == b'\n') {
                Some(end) => (&available[..end], true),
                None => (available, false),
            };
            anyhow::ensure!(
                line.len() + chunk.len() <= limit,
                "a request line exceeded {limit} bytes"
            );
            line.extend_from_slice(chunk);
            (chunk.len() + usize::from(complete), complete)
        };
        reader.consume_unpin(used);
        if complete {
            return Ok(true);
        }
    }
}

async fn write_replies(
    mut outgoing: mpsc::Receiver<String>,
    mut writer: impl AsyncWrite + Unpin,
) -> anyhow::Result<()> {
    while let Some(message) = outgoing.next().await {
        writer.write_all(message.as_bytes()).await?;
        writer.write_all(b"\n").await?;
        writer.flush().await?;
    }
    Ok(())
}

struct InFlightCall {
    id: Value,
    tool: &'static str,
    task: Task<()>,
    cancellation: watch::Sender<bool>,
    card: Rc<ToolCard>,
}

/// Why Studio ended a call. The agent waits for a reply to every request it
/// did not cancel itself, so only those two cases go unanswered.
#[derive(Clone, Copy, Debug)]
enum CancelReason {
    Agent,
    RelayClosed,
    TurnStopped,
    SessionEnded,
    Restricted,
}

impl CancelReason {
    fn text(self) -> &'static str {
        match self {
            CancelReason::Agent => "cancelled by the agent",
            CancelReason::RelayClosed => "the relay closed",
            CancelReason::TurnStopped => "Cancelled: the engineer stopped the turn",
            CancelReason::SessionEnded => "Cancelled: the agent session ended",
            CancelReason::Restricted => RESTRICTED_MESSAGE,
        }
    }

    fn replies(self) -> bool {
        matches!(
            self,
            CancelReason::TurnStopped | CancelReason::SessionEnded | CancelReason::Restricted
        )
    }

    fn card_status(self) -> acp::ToolCallStatus {
        match self {
            CancelReason::Restricted => acp::ToolCallStatus::Failed,
            _ => acp::ToolCallStatus::Cancelled,
        }
    }
}

/// The one live relay of one agent session.
struct Connection {
    bridge: Rc<Bridge>,
    token: String,
    outgoing: mpsc::Sender<String>,
    closed: bool,
}

impl Connection {
    /// The relay's first line names its session; anything else is refused, as
    /// is a second relay for a session that already has one.
    fn accept(bridge: Rc<Bridge>, hello: &Value, outgoing: mpsc::Sender<String>) -> Option<Self> {
        let token = hello.get("session")?.as_str()?.to_owned();
        {
            let mut sessions = bridge.sessions.borrow_mut();
            let session = sessions.get_mut(&token)?;
            if session.relay.is_some() {
                return None;
            }
            session.relay = Some(outgoing.clone());
            log::info!("BKPT MCP: relay connected for {}", session.conversation());
        }
        Some(Self {
            bridge,
            token,
            outgoing,
            closed: false,
        })
    }

    fn handle_message(&mut self, message: Value, cx: &mut App) {
        let Some(method) = message.get("method").and_then(Value::as_str) else {
            return;
        };
        let params = message.get("params").cloned();
        let Some(id) = message.get("id").filter(|id| !id.is_null()).cloned() else {
            if method == "notifications/cancelled" {
                self.cancel(params.as_ref(), cx);
            }
            return;
        };
        match method {
            "initialize" => {
                let result = self.initialize(params.as_ref());
                self.respond(id, result);
            }
            "ping" => self.respond(id, Ok(json!({}))),
            "tools/list" => {
                let result = self.bridge.tool_listing(&self.token, cx);
                self.respond(id, result);
            }
            "tools/call" => self.call_tool(id, params, cx),
            _ => self.send(json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": {"code": -32601, "message": format!("Method not found: {method}")},
            })),
        }
    }

    fn initialize(&self, params: Option<&Value>) -> Result<Value, String> {
        let requested = params
            .and_then(|params| params.get("protocolVersion"))
            .and_then(Value::as_str)
            .filter(|version| KNOWN_PROTOCOL_VERSIONS.contains(version))
            .unwrap_or(LATEST_PROTOCOL_VERSION);
        let mut response = to_value(InitializeResponse {
            protocol_version: ProtocolVersion(requested.into()),
            capabilities: ServerCapabilities {
                tools: Some(ToolsCapabilities { list_changed: None }),
                ..ServerCapabilities::default()
            },
            server_info: Implementation {
                name: "bkpt-studio".into(),
                title: Some("BKPT Studio".into()),
                version: env!("CARGO_PKG_VERSION").into(),
                description: None,
            },
            meta: None,
        })?;
        if let Some(object) = response.as_object_mut() {
            object.insert("instructions".into(), self.bridge.instructions().into());
        }
        Ok(response)
    }

    fn call_tool(&mut self, id: Value, params: Option<Value>, cx: &mut App) {
        let params: CallToolParams = match serde_json::from_value(params.unwrap_or(Value::Null)) {
            Ok(params) => params,
            Err(error) => {
                return self.send(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": {"code": -32602, "message": format!("Invalid tools/call parameters: {error}")},
                }));
            }
        };
        let arguments = params.arguments.unwrap_or_else(|| json!({}));
        if params.name == SKILL_TOOL {
            let result = tool_result(self.bridge.load_skill(&arguments));
            return self.respond(id, result);
        }
        let Some(tool_name) = TOOL_NAMES.iter().copied().find(|name| *name == params.name) else {
            return self.send(json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": {"code": -32602, "message": format!("Unknown tool: {}", params.name)},
            }));
        };
        let key = id.to_string();
        let found = self
            .bridge
            .sessions
            .borrow()
            .get(&self.token)
            .map(|session| {
                let in_flight = session.calls.contains_key(&key);
                let running = session.calls.len();
                session.bound.as_ref().and_then(|bound| {
                    Some((
                        bound.tools.get(tool_name)?.clone(),
                        bound.thread.clone(),
                        bound.fs.clone(),
                        bound.conversation.clone(),
                        in_flight,
                        running,
                    ))
                })
            });
        let (tool, thread, fs, conversation, in_flight, running) = match found {
            None => {
                let result = tool_result(Err("The agent session has ended".into()));
                return self.respond(id, result);
            }
            Some(None) => {
                let result = tool_result(Err("The agent session is not ready yet".into()));
                return self.respond(id, result);
            }
            Some(Some(found)) => found,
        };
        // A second reply under one id would answer the wrong request, so the
        // running call keeps the id and the new request is refused.
        if in_flight {
            return self.send(json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": {"code": -32600, "message": "This request id is already in flight"},
            }));
        }
        if running >= MAX_CALLS {
            let result = tool_result(Err(format!(
                "{MAX_CALLS} BKPT calls are already running in this session; wait for one to finish"
            )));
            return self.respond(id, result);
        }
        // A workspace can become restricted after the agent listed the tools.
        if !tool.allow_in_restricted_mode() && self.bridge.restricted(&self.token, cx) {
            let result = tool_result(Err(RESTRICTED_MESSAGE.into()));
            return self.respond(id, result);
        }
        let summary = call_summary(&arguments);
        log::debug!("BKPT MCP: call {key} {tool_name}{summary} started in {conversation}");
        let card = Rc::new(ToolCard {
            thread,
            id: acp::ToolCallId::new(format!("bkpt-studio-{}", uuid::Uuid::new_v4())),
            title: tool.initial_title(arguments.clone(), cx).to_string(),
            shown: Cell::new(false),
        });
        let site = CallSite {
            bridge: Rc::downgrade(&self.bridge),
            token: self.token.clone(),
            key: key.clone(),
            allow_in_restricted_mode: tool.allow_in_restricted_mode(),
        };
        let (run, cancellation) = run_tool_call(tool, arguments, card.clone(), site, fs, cx);
        let task = cx.spawn({
            let bridge = Rc::downgrade(&self.bridge);
            let token = self.token.clone();
            let key = key.clone();
            let id = id.clone();
            let mut outgoing = self.outgoing.clone();
            async move |cx| {
                let mut run = run.fuse();
                let outcome = {
                    let mut slow = cx.background_executor().timer(SLOW_CALL).fuse();
                    select_biased! {
                        outcome = run => outcome,
                        _ = slow => {
                            log::info!(
                                "BKPT MCP: call {key} {tool_name}{summary} in {conversation} has run for more than {} s",
                                SLOW_CALL.as_secs()
                            );
                            (&mut run).await
                        }
                    }
                };
                log::debug!(
                    "BKPT MCP: call {key} {tool_name} finished in {conversation} (error: {})",
                    outcome.is_err()
                );
                if let Some(bridge) = bridge.upgrade()
                    && let Some(call) = bridge.take_call(&token, &key)
                {
                    call.task.detach();
                    cx.update(|cx| bridge.refresh_session_pills(&token, cx));
                }
                let result = tool_result(outcome);
                if outgoing
                    .send(response(id, result).to_string())
                    .await
                    .is_err()
                {
                    log::debug!("The BKPT MCP relay closed before a reply was sent");
                }
            }
        });
        let call = InFlightCall {
            id,
            tool: tool_name,
            task,
            cancellation,
            card,
        };
        let orphan = {
            let mut sessions = self.bridge.sessions.borrow_mut();
            match sessions.get_mut(&self.token) {
                Some(session) => {
                    session.calls.insert(key, call);
                    session.calls_started += 1;
                    if session.pill_order.is_none() {
                        session.pill_order = Some(self.bridge.next_pill.get());
                        self.bridge.next_pill.set(self.bridge.next_pill.get() + 1);
                    }
                    None
                }
                None => Some(call),
            }
        };
        self.bridge.refresh_session_pills(&self.token, cx);
        if let Some(orphan) = orphan {
            let conversation = self.bridge.conversation(&self.token);
            cancel_call(
                orphan,
                &conversation,
                CancelReason::SessionEnded,
                Some(&self.outgoing),
                cx,
            );
        }
    }

    fn cancel(&mut self, params: Option<&Value>, cx: &mut App) {
        let Some(request_id) = params.and_then(|params| params.get("requestId")) else {
            return;
        };
        if let Some(call) = self.bridge.take_call(&self.token, &request_id.to_string()) {
            let conversation = self.bridge.conversation(&self.token);
            cancel_call(call, &conversation, CancelReason::Agent, None, cx);
            self.bridge.refresh_session_pills(&self.token, cx);
        }
    }

    fn close(&mut self, cx: &mut App) {
        let (calls, conversation) = self.bridge.take_calls(&self.token);
        for call in calls {
            cancel_call(call, &conversation, CancelReason::RelayClosed, None, cx);
        }
        self.bridge.refresh_session_pills(&self.token, cx);
    }

    fn respond(&mut self, id: Value, result: Result<Value, String>) {
        self.send(response(id, result));
    }

    /// A relay that stops reading its replies is closed rather than buffered.
    fn send(&mut self, message: Value) {
        if let Err(error) = self.outgoing.try_send(message.to_string()) {
            if error.is_full() {
                log::warn!("Closing a BKPT MCP relay that stopped reading its replies");
                self.closed = true;
            } else {
                log::debug!("The BKPT MCP relay closed before a reply was sent");
            }
        }
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        if let Some(session) = self.bridge.sessions.borrow_mut().get_mut(&self.token) {
            session.relay = None;
            log::info!("BKPT MCP: relay closed for {}", session.conversation());
        }
    }
}

fn cancel_call(
    mut call: InFlightCall,
    conversation: &str,
    reason: CancelReason,
    relay: Option<&mpsc::Sender<String>>,
    cx: &mut App,
) {
    log::info!(
        "BKPT MCP: cancelled call {} {} in {conversation}: {}",
        call.id,
        call.tool,
        reason.text()
    );
    if call.cancellation.send(true).is_err() {
        log::debug!("A cancelled BKPT tool call had already finished");
    }
    call.card.finish(reason.card_status(), cx);
    drop(call.task);
    if let (true, Some(relay)) = (reason.replies(), relay) {
        let mut relay = relay.clone();
        let reply = response(call.id, tool_result(Err(reason.text().into()))).to_string();
        cx.spawn(async move |_| {
            if relay.send(reply).await.is_err() {
                log::debug!("The BKPT MCP relay closed before a cancellation was answered");
            }
        })
        .detach();
    }
}

/// The action and operation of a call, for the log; never its other arguments.
fn call_summary(arguments: &Value) -> String {
    ["action", "operation"]
        .iter()
        .filter_map(|field| arguments.get(*field).and_then(Value::as_str))
        .map(|value| format!(" {value}"))
        .collect()
}

fn response(id: Value, result: Result<Value, String>) -> Value {
    match result {
        Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
        Err(message) => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {"code": -32603, "message": message},
        }),
    }
}

fn tool_result(outcome: Result<String, String>) -> Result<Value, String> {
    let (text, is_error) = match outcome {
        Ok(text) => (text, false),
        Err(text) => (text, true),
    };
    to_value(CallToolResponse {
        content: vec![ToolResponseContent::Text { text }],
        is_error: Some(is_error),
        meta: None,
        structured_content: None,
    })
}

fn to_value(value: impl Serialize) -> Result<Value, String> {
    serde_json::to_value(value).map_err(|error| error.to_string())
}

/// The Studio-authored card in the external chat that carries a tool's
/// prompts. It appears only when the tool asks the human something. Its id is
/// unguessable so an agent's own tool call updates cannot address it.
struct ToolCard {
    thread: WeakEntity<AcpThread>,
    id: acp::ToolCallId,
    title: String,
    shown: Cell<bool>,
}

impl ToolCard {
    fn show(&self, cx: &mut App) -> anyhow::Result<()> {
        if self.shown.get() {
            return Ok(());
        }
        let update = acp::ToolCallUpdate::new(self.id.clone())
            .title(self.title.clone())
            .kind(acp::ToolKind::Execute)
            .status(acp::ToolCallStatus::InProgress);
        self.thread
            .update(cx, |thread, cx| thread.upsert_local_tool_call(update, cx))??;
        self.shown.set(true);
        Ok(())
    }

    /// One of this card's prompts waits for the engineer.
    fn awaiting(&self, cx: &App) -> bool {
        self.shown.get()
            && self.thread.upgrade().is_some_and(|thread| {
                thread
                    .read(cx)
                    .tool_call(&self.id)
                    .is_some_and(|(_, call)| call.authorization_id().is_some())
            })
    }

    fn cancelled_in_thread(&self, cx: &App) -> bool {
        self.shown.get()
            && self.thread.upgrade().is_some_and(|thread| {
                thread
                    .read(cx)
                    .tool_call(&self.id)
                    .is_some_and(|(_, call)| {
                        call.cancelled_locally()
                            || matches!(call.status(), acp_thread::ToolCallStatus::Canceled)
                    })
            })
    }

    fn finish(&self, status: acp::ToolCallStatus, cx: &mut App) {
        if !self.shown.replace(false) {
            return;
        }
        let update = acp::ToolCallUpdate::new(self.id.clone()).status(status);
        if let Err(error) = self
            .thread
            .update(cx, |thread, cx| thread.upsert_local_tool_call(update, cx))
            .and_then(|result| result)
        {
            log::debug!("Could not settle a BKPT tool card: {error:#}");
        }
    }
}

/// Where a running call lives, for a prompt answered after something changed.
#[derive(Clone)]
struct CallSite {
    bridge: Weak<Bridge>,
    token: String,
    key: String,
    allow_in_restricted_mode: bool,
}

fn run_tool_call(
    tool: Arc<dyn AnyAgentTool>,
    arguments: Value,
    card: Rc<ToolCard>,
    site: CallSite,
    fs: Option<Arc<dyn Fs>>,
    cx: &mut App,
) -> (Task<Result<String, String>>, watch::Sender<bool>) {
    let (stream, mut events, cancellation) = ToolCallEventStream::detached(card.id.clone(), fs);
    let run = tool.run(ToolInput::ready(arguments), stream, cx);
    let task = cx.spawn(async move |cx| {
        let mut run = run.fuse();
        let outcome = loop {
            select_biased! {
                outcome = run => break outcome,
                event = events.next() => match event {
                    Some(Ok(ThreadEvent::ToolCallAuthorization(authorization))) => {
                        cx.update(|cx| forward_authorization(&card, authorization, site.clone(), cx));
                    }
                    Some(Ok(ThreadEvent::ToolCallAuthorizationResolved { tool_call_id, outcome })) => {
                        cx.update(|cx| forward_resolution(&card, tool_call_id, outcome, cx));
                    }
                    // Requests this bridge cannot show (an elicitation) are dropped, so
                    // the tool sees a closed channel instead of waiting forever.
                    Some(Ok(_)) => {}
                    Some(Err(error)) => log::warn!("BKPT tool event failed: {error:#}"),
                    None => break (&mut run).await,
                },
            }
        };
        let (status, outcome) = match outcome {
            Ok(output) => (acp::ToolCallStatus::Completed, Ok(output_text(output))),
            Err(output) => (acp::ToolCallStatus::Failed, Err(output_text(output))),
        };
        cx.update(|cx| card.finish(status, cx));
        outcome
    });
    (task, cancellation)
}

fn forward_authorization(
    card: &ToolCard,
    authorization: ToolCallAuthorization,
    site: CallSite,
    cx: &mut App,
) {
    let ToolCallAuthorization {
        tool_call,
        options,
        response,
        kind,
        ..
    } = authorization;
    let requested = card.show(cx).and_then(|()| {
        card.thread
            .update(cx, |thread, cx| {
                thread.request_tool_call_update_authorization(tool_call, options, kind, cx)
            })
            .and_then(|requested| requested)
    });
    let outcome = match requested {
        Ok(outcome) => outcome,
        Err(error) => {
            log::warn!("Could not show a BKPT prompt in the agent chat: {error:#}");
            return;
        }
    };
    cx.spawn(async move |cx| {
        // A follow-up message cancels the card before this resolves, so only
        // a selection is passed on.
        let RequestPermissionOutcome::Selected(selected) = outcome.await else {
            return;
        };
        let restricted = cx.update(|cx| {
            !site.allow_in_restricted_mode
                && site
                    .bridge
                    .upgrade()
                    .is_some_and(|bridge| bridge.restricted(&site.token, cx))
        });
        if restricted {
            if let Some(bridge) = site.bridge.upgrade() {
                cx.update(|cx| bridge.end_restricted_call(&site.token, &site.key, cx));
            }
            return;
        }
        if response.send(selected).is_err() {
            log::debug!("A BKPT tool stopped waiting for its prompt");
        }
    })
    .detach();
}

/// A prompt the tool settled itself (a settings change) stops offering choices.
fn forward_resolution(
    card: &ToolCard,
    tool_call_id: acp::ToolCallId,
    outcome: SelectedPermissionOutcome,
    cx: &mut App,
) {
    if !card.shown.get() {
        return;
    }
    if let Err(error) = card.thread.update(cx, |thread, cx| {
        thread.authorize_tool_call(tool_call_id, outcome, cx)
    }) {
        log::debug!("Could not settle a BKPT prompt: {error:#}");
    }
}

fn output_text(output: AgentToolOutput) -> String {
    output
        .llm_output
        .into_iter()
        .filter_map(|content| match content {
            LanguageModelToolResultContent::Text(text) => Some(text.to_string()),
            LanguageModelToolResultContent::Image(_) => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Relay mode: copies the agent's stdio to the Studio socket and back, then exits.
pub fn relay_main(socket: &str) -> ! {
    match relay(socket) {
        Ok(()) => std::process::exit(0),
        Err(error) => {
            eprintln!("bkpt-mcp-relay: {error:#}");
            std::process::exit(1);
        }
    }
}

fn relay(socket: &str) -> anyhow::Result<()> {
    use std::io::Write as _;

    let token = std::env::var(SESSION_VARIABLE)
        .with_context(|| format!("{SESSION_VARIABLE} is not set"))?;
    let stream = net::UnixStream::connect(socket)
        .with_context(|| format!("connecting to BKPT Studio at {socket}"))?;
    let (mut reader, mut writer) = split_stream(stream)?;
    writer
        .write_all(format!("{}\n", json!({ "session": token })).as_bytes())
        .context("greeting BKPT Studio")?;
    let (finished_tx, finished_rx) = std::sync::mpsc::channel();
    std::thread::spawn({
        let finished_tx = finished_tx.clone();
        move || {
            let copied = copy_flushing(&mut std::io::stdin().lock(), &mut writer)
                .context("forwarding the agent's requests");
            finished_tx.send(copied).ok();
        }
    });
    std::thread::spawn(move || {
        let copied = copy_flushing(&mut reader, &mut std::io::stdout().lock())
            .context("forwarding Studio's replies");
        finished_tx.send(copied).ok();
    });
    finished_rx
        .recv()
        .context("the relay threads ended without a result")?
}

fn copy_flushing(
    from: &mut impl std::io::Read,
    to: &mut impl std::io::Write,
) -> std::io::Result<()> {
    let mut buffer = [0u8; 8192];
    loop {
        let read = match from.read(&mut buffer) {
            Ok(0) => return Ok(()),
            Ok(read) => read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        to.write_all(&buffer[..read])?;
        to.flush()?;
    }
}

#[cfg(target_os = "windows")]
fn split_stream(
    stream: net::UnixStream,
) -> anyhow::Result<(net::OwnedReadHalf, net::OwnedWriteHalf)> {
    Ok(stream.into_split())
}

#[cfg(not(target_os = "windows"))]
fn split_stream(stream: net::UnixStream) -> anyhow::Result<(net::UnixStream, net::UnixStream)> {
    let reader = stream.try_clone().context("splitting the Studio socket")?;
    Ok((reader, stream))
}

#[cfg(test)]
mod tests {
    use super::*;
    use acp_thread::AgentConnection as _;
    use futures::TryStreamExt as _;
    use gpui::{SharedString, TestAppContext};
    use std::sync::{
        Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    };

    type Published = Vec<(String, String, ExternalAgentState, u64)>;

    #[derive(Default)]
    struct HostState {
        restricted: Cell<bool>,
        stopped: RefCell<Vec<String>>,
        ended: RefCell<Vec<String>>,
        published: RefCell<Vec<Published>>,
    }

    impl HostState {
        fn last_published(&self) -> Option<Published> {
            self.published.borrow().last().cloned()
        }
    }

    struct FakeHost(Rc<HostState>);

    impl BridgeHost for FakeHost {
        fn restricted(&self, _: &WeakEntity<Project>, _: &App) -> bool {
            self.0.restricted.get()
        }
        fn turn_stopped(&self, _: EntityId, conversation: &str, _: &mut App) {
            self.0.stopped.borrow_mut().push(conversation.to_owned());
        }
        fn conversation_ended(&self, _: EntityId, conversation: String, _: &mut App) {
            self.0.ended.borrow_mut().push(conversation);
        }
        fn drives(&self, _: EntityId, _: &str, _: &App) -> bool {
            false
        }
        fn publish_chats(&self, _: EntityId, chats: Vec<ExternalAgentChat>, _: &mut App) -> bool {
            self.0.published.borrow_mut().push(
                chats
                    .into_iter()
                    .map(|chat| (chat.key, chat.label, chat.state, chat.calls_started))
                    .collect(),
            );
            true
        }
    }

    fn bridge(cx: &mut TestAppContext) -> (Rc<Bridge>, Rc<HostState>) {
        let state = Rc::new(HostState::default());
        let bridge = cx.update(|cx| Bridge::new(Box::new(FakeHost(state.clone())), cx));
        (bridge, state)
    }

    fn add_session(bridge: &Bridge, token: &str) {
        bridge.sessions.borrow_mut().insert(
            token.into(),
            Session {
                project: WeakEntity::new_invalid(),
                relay: None,
                bound: None,
                calls: HashMap::new(),
                calls_started: 0,
                pill_order: None,
                cancels_seen: 0,
                stopped_for_cancel: false,
            },
        );
    }

    fn target(thread_id: u64, session_id: &str) -> BindTarget {
        BindTarget {
            thread: WeakEntity::new_invalid(),
            thread_id: EntityId::from(thread_id),
            agent: "agent".into(),
            label: "Test Agent".into(),
            session_id: session_id.into(),
            project: WeakEntity::new_invalid(),
            project_id: EntityId::from(9u64),
            fs: None,
        }
    }

    fn set_tool(bridge: &Bridge, token: &str, name: &'static str, tool: Arc<dyn AnyAgentTool>) {
        if let Some(bound) = bridge
            .sessions
            .borrow_mut()
            .get_mut(token)
            .and_then(|session| session.bound.as_mut())
        {
            bound.tools.insert(name, tool);
        }
    }

    fn bind_with_tool(bridge: &Bridge, token: &str, tool: Arc<dyn AnyAgentTool>) {
        bridge.bind_session(token, target(1, "session"));
        set_tool(bridge, token, DebugTool::NAME, tool);
    }

    fn connection(
        bridge: &Rc<Bridge>,
        token: &str,
    ) -> Option<(Connection, mpsc::Receiver<String>)> {
        let (outgoing_tx, outgoing_rx) = mpsc::channel(QUEUE_CAPACITY);
        Connection::accept(bridge.clone(), &json!({"session": token}), outgoing_tx)
            .map(|connection| (connection, outgoing_rx))
    }

    fn reply(outgoing: &mut mpsc::Receiver<String>) -> Value {
        let line = outgoing.try_recv().expect("a reply");
        serde_json::from_str(&line).unwrap()
    }

    fn replies(outgoing: &mut mpsc::Receiver<String>) -> Vec<Value> {
        std::iter::from_fn(|| outgoing.try_recv().ok())
            .map(|line| serde_json::from_str(&line).unwrap())
            .collect()
    }

    fn call(id: u64, tool: &str) -> Value {
        json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":tool,"arguments":{}}})
    }

    struct DropFlag(Arc<AtomicBool>);
    impl Drop for DropFlag {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    /// Waits until dropped, or asks the human first when `prompts` is set
    /// and then answers "approved".
    struct WaitingTool {
        started: Arc<AtomicUsize>,
        dropped: Arc<AtomicBool>,
        prompts: bool,
    }

    impl WaitingTool {
        fn new(prompts: bool) -> (Arc<AtomicUsize>, Arc<AtomicBool>, Arc<dyn AnyAgentTool>) {
            let started = Arc::new(AtomicUsize::new(0));
            let dropped = Arc::new(AtomicBool::new(false));
            let tool = WaitingTool {
                started: started.clone(),
                dropped: dropped.clone(),
                prompts,
            }
            .erase();
            (started, dropped, tool)
        }
    }

    impl AgentTool for WaitingTool {
        type Input = Value;
        type Output = String;
        const NAME: &'static str = "waiting";
        fn kind() -> acp::ToolKind {
            acp::ToolKind::Execute
        }
        fn allow_in_restricted_mode() -> bool {
            false
        }
        fn initial_title(&self, _: Result<Value, Value>, _: &mut App) -> SharedString {
            "Wait".into()
        }
        fn run(
            self: Arc<Self>,
            _: ToolInput<Value>,
            event_stream: ToolCallEventStream,
            cx: &mut App,
        ) -> Task<Result<String, String>> {
            self.started.fetch_add(1, Ordering::SeqCst);
            let dropped = DropFlag(self.dropped.clone());
            let decision = self.prompts.then(|| {
                event_stream.prompt_for_decision(
                    Some("Attach?".into()),
                    None,
                    crate::writer_choices(),
                    cx,
                )
            });
            cx.spawn(async move |_| {
                let _dropped = dropped;
                match decision {
                    Some(decision) => {
                        decision.await.map_err(|error| error.to_string())?;
                        Ok("approved".into())
                    }
                    None => {
                        futures::future::pending::<()>().await;
                        Ok(String::new())
                    }
                }
            })
        }
    }

    /// Answers "done" when its gate opens.
    struct GatedTool {
        gate: RefCell<Option<oneshot::Receiver<()>>>,
    }

    impl GatedTool {
        fn new() -> (oneshot::Sender<()>, Arc<dyn AnyAgentTool>) {
            let (open, gate) = oneshot::channel();
            (
                open,
                GatedTool {
                    gate: RefCell::new(Some(gate)),
                }
                .erase(),
            )
        }
    }

    impl AgentTool for GatedTool {
        type Input = Value;
        type Output = String;
        const NAME: &'static str = "gated";
        fn kind() -> acp::ToolKind {
            acp::ToolKind::Execute
        }
        fn initial_title(&self, _: Result<Value, Value>, _: &mut App) -> SharedString {
            "Gated".into()
        }
        fn run(
            self: Arc<Self>,
            _: ToolInput<Value>,
            _: ToolCallEventStream,
            cx: &mut App,
        ) -> Task<Result<String, String>> {
            let gate = self.gate.borrow_mut().take();
            cx.spawn(async move |_| {
                gate.ok_or("ran twice")?
                    .await
                    .map_err(|_| "gate dropped".to_string())?;
                Ok("done".into())
            })
        }
    }

    async fn test_thread(cx: &mut TestAppContext) -> Entity<AcpThread> {
        cx.update(|cx| {
            let mut store = settings::SettingsStore::test(cx);
            store.register_setting::<feature_flags::FeatureFlagsSettings>();
            cx.set_global(store);
        });
        let fs = project::FakeFs::new(cx.executor());
        let project = Project::test(fs, [], cx).await;
        let agent = Rc::new(acp_thread::StubAgentConnection::new());
        cx.update(|cx| {
            agent.new_session(
                project,
                util::path_list::PathList::new(&[std::path::Path::new(util::path!("/test"))]),
                cx,
            )
        })
        .await
        .unwrap()
    }

    fn bind_thread(
        bridge: &Rc<Bridge>,
        token: &str,
        thread: &Entity<AcpThread>,
        cx: &mut TestAppContext,
    ) -> Box<dyn Any> {
        let binding: Box<dyn SessionMcpBinding> = Box::new(Binding {
            bridge: Rc::downgrade(bridge),
            token: Some(token.into()),
        });
        cx.update(|cx| binding.bind(thread, cx))
    }

    fn card_of(bridge: &Bridge, token: &str, id: u64) -> acp::ToolCallId {
        bridge.sessions.borrow()[token].calls[&json!(id).to_string()]
            .card
            .id
            .clone()
    }

    #[gpui::test]
    fn initialize_names_the_skills_and_the_skill_tool(cx: &mut TestAppContext) {
        let (bridge, _) = bridge(cx);
        add_session(&bridge, "token");
        let (mut connection, mut outgoing) = connection(&bridge, "token").unwrap();
        cx.update(|cx| {
            connection.handle_message(
                json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}),
                cx,
            )
        });
        let reply = reply(&mut outgoing);
        assert_eq!(reply["id"], 1);
        assert_eq!(reply["result"]["protocolVersion"], "2025-06-18");
        assert!(reply["result"]["capabilities"]["tools"].is_object());
        let instructions = reply["result"]["instructions"].as_str().unwrap();
        assert!(instructions.contains("- bkpt-debug: "), "{instructions}");
        assert!(instructions.contains("bkpt_skill"), "{instructions}");
    }

    #[gpui::test]
    fn tools_list_has_the_seven_tools_and_the_skill_tool(cx: &mut TestAppContext) {
        let (bridge, _) = bridge(cx);
        add_session(&bridge, "token");
        let (mut connection, mut outgoing) = connection(&bridge, "token").unwrap();
        cx.update(|cx| {
            connection.handle_message(json!({"jsonrpc":"2.0","id":"list","method":"tools/list"}), cx)
        });
        let reply = reply(&mut outgoing);
        assert_eq!(reply["id"], "list");
        let tools = reply["result"]["tools"].as_array().unwrap();
        let capture = tools.iter().find(|tool| tool["name"] == "bkpt_viewalyzer").unwrap();
        for argument in ["roles", "core_role", "reset_board", "duration_ms", "query", "channel"] {
            assert!(capture["inputSchema"]["properties"].get(argument).is_some(), "{argument}");
        }
        let mut names = tools
            .iter()
            .map(|tool| tool["name"].as_str().unwrap())
            .collect::<Vec<_>>();
        names.sort_unstable();
        assert_eq!(
            names,
            [
                "bkpt_bench",
                "bkpt_debug",
                "bkpt_firmware",
                "bkpt_setup",
                "bkpt_skill",
                "bkpt_system",
                "bkpt_viewalyzer",
                "bkpt_views"
            ]
        );
        for tool in tools {
            assert_eq!(tool["inputSchema"]["type"], "object", "{tool}");
            assert!(
                tool["description"].as_str().is_some_and(|text| !text.trim().is_empty()),
                "{tool}"
            );
        }
    }

    #[gpui::test]
    fn the_skill_tool_serves_embedded_skills(cx: &mut TestAppContext) {
        let (bridge, _) = bridge(cx);
        add_session(&bridge, "token");
        let (mut connection, mut outgoing) = connection(&bridge, "token").unwrap();
        let expected = agent_skills::builtin_skills()
            .into_iter()
            .find(|skill| skill.name == "bkpt-debug")
            .and_then(|skill| skill.embedded_body)
            .unwrap();
        cx.update(|cx| {
            connection.handle_message(
                json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"bkpt_skill","arguments":{"name":"bkpt-debug"}}}),
                cx,
            );
            connection.handle_message(
                json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"bkpt_skill","arguments":{"name":"no-such-skill"}}}),
                cx,
            );
        });
        let found = reply(&mut outgoing);
        assert_eq!(found["result"]["isError"], false);
        assert_eq!(found["result"]["content"][0]["text"], expected);
        let missing = reply(&mut outgoing);
        assert_eq!(missing["id"], 3);
        assert_eq!(missing["result"]["isError"], true);
        assert!(
            missing["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("bkpt-debug")
        );
    }

    #[gpui::test]
    fn a_call_before_the_session_is_bound_returns_an_error_result(cx: &mut TestAppContext) {
        let (bridge, _) = bridge(cx);
        add_session(&bridge, "token");
        let (mut connection, mut outgoing) = connection(&bridge, "token").unwrap();
        cx.update(|cx| connection.handle_message(call(4, "bkpt_debug"), cx));
        let reply = reply(&mut outgoing);
        assert_eq!(reply["id"], 4);
        assert_eq!(reply["result"]["isError"], true);
        assert_eq!(
            reply["result"]["content"][0]["text"],
            "The agent session is not ready yet"
        );
    }

    #[gpui::test]
    fn unknown_and_second_relays_are_refused(cx: &mut TestAppContext) {
        let (bridge, _) = bridge(cx);
        add_session(&bridge, "token");
        assert!(connection(&bridge, "other").is_none());
        let (outgoing_tx, _outgoing_rx) = mpsc::channel(QUEUE_CAPACITY);
        assert!(
            Connection::accept(bridge.clone(), &json!({"hello": "token"}), outgoing_tx).is_none()
        );
        let first = connection(&bridge, "token");
        assert!(first.is_some());
        assert!(connection(&bridge, "token").is_none(), "one relay per session");
        drop(first);
        assert!(
            connection(&bridge, "token").is_some(),
            "a closed relay frees the session"
        );
    }

    #[gpui::test]
    fn a_cancelled_notification_stops_the_call(cx: &mut TestAppContext) {
        let (bridge, _) = bridge(cx);
        add_session(&bridge, "token");
        let (_, dropped, tool) = WaitingTool::new(false);
        bind_with_tool(&bridge, "token", tool);
        let (mut connection, mut outgoing) = connection(&bridge, "token").unwrap();
        cx.update(|cx| connection.handle_message(call(7, "bkpt_debug"), cx));
        cx.run_until_parked();
        assert!(outgoing.try_recv().is_err(), "the call is still running");
        assert!(!dropped.load(Ordering::SeqCst));
        cx.update(|cx| {
            connection.handle_message(
                json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":7}}),
                cx,
            )
        });
        cx.run_until_parked();
        assert!(dropped.load(Ordering::SeqCst), "the tool's work was dropped");
        assert!(bridge.sessions.borrow()["token"].calls.is_empty());
        assert!(
            outgoing.try_recv().is_err(),
            "a request the agent cancelled gets no reply"
        );
    }

    #[gpui::test]
    fn a_reused_request_id_is_refused_and_the_running_call_continues(cx: &mut TestAppContext) {
        let (bridge, _) = bridge(cx);
        add_session(&bridge, "token");
        let (_, dropped, tool) = WaitingTool::new(false);
        bind_with_tool(&bridge, "token", tool);
        let (mut connection, mut outgoing) = connection(&bridge, "token").unwrap();
        cx.update(|cx| connection.handle_message(call(8, "bkpt_debug"), cx));
        cx.update(|cx| connection.handle_message(call(8, "bkpt_debug"), cx));
        cx.run_until_parked();
        let refused = reply(&mut outgoing);
        assert_eq!(refused["id"], 8);
        assert_eq!(refused["error"]["code"], -32600);
        assert!(!dropped.load(Ordering::SeqCst));
        assert_eq!(bridge.sessions.borrow()["token"].calls.len(), 1);
    }

    #[gpui::test]
    fn a_restricted_workspace_refuses_and_hides_the_tools(cx: &mut TestAppContext) {
        let (bridge, host) = bridge(cx);
        add_session(&bridge, "token");
        let (started, _, tool) = WaitingTool::new(false);
        bind_with_tool(&bridge, "token", tool);
        let (mut connection, mut outgoing) = connection(&bridge, "token").unwrap();
        cx.update(|cx| connection.handle_message(call(1, "bkpt_debug"), cx));
        cx.run_until_parked();
        assert_eq!(
            started.load(Ordering::SeqCst),
            1,
            "a trusted workspace runs the tool"
        );

        host.restricted.set(true);
        cx.update(|cx| connection.handle_message(call(2, "bkpt_debug"), cx));
        cx.run_until_parked();
        let refused = reply(&mut outgoing);
        assert_eq!(refused["id"], 2);
        assert_eq!(refused["result"]["isError"], true);
        assert_eq!(refused["result"]["content"][0]["text"], RESTRICTED_MESSAGE);
        assert_eq!(started.load(Ordering::SeqCst), 1, "refused before the tool ran");

        cx.update(|cx| {
            connection.handle_message(json!({"jsonrpc":"2.0","id":3,"method":"tools/list"}), cx)
        });
        let listing = reply(&mut outgoing);
        let names = listing["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["name"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>();
        assert_eq!(names, [SKILL_TOOL]);
    }

    #[gpui::test]
    fn two_sessions_with_one_agent_session_id_stay_apart(cx: &mut TestAppContext) {
        let (bridge, host) = bridge(cx);
        add_session(&bridge, "first");
        add_session(&bridge, "second");
        let first = bridge.bind_session("first", target(1, "same")).unwrap();
        let second = bridge.bind_session("second", target(2, "same")).unwrap();
        assert_eq!(first, "agent:same");
        assert_ne!(
            first, second,
            "a grant to one conversation never matches the other"
        );

        cx.update(|cx| bridge.end_session("second", cx));
        assert_eq!(*host.ended.borrow(), [second.clone()]);
        let sessions = bridge.sessions.borrow();
        assert_eq!(
            sessions["first"].bound.as_ref().unwrap().conversation,
            first,
            "closing one session leaves the other bound"
        );
        drop(sessions);
        cx.update(|cx| bridge.end_session("second", cx));
        assert_eq!(host.ended.borrow().len(), 1, "cleanup runs once");
    }

    #[gpui::test]
    fn a_stop_without_a_reason_leaves_calls_running(cx: &mut TestAppContext) {
        let (bridge, host) = bridge(cx);
        add_session(&bridge, "token");
        let (open, tool) = GatedTool::new();
        bind_with_tool(&bridge, "token", tool);
        let (mut connection, mut outgoing) = connection(&bridge, "token").unwrap();
        cx.update(|cx| connection.handle_message(call(1, "bkpt_debug"), cx));
        cx.run_until_parked();
        cx.update(|cx| bridge.turn_ended("token", None, cx));
        cx.update(|cx| bridge.turn_ended("token", Some(&acp::StopReason::EndTurn), cx));
        cx.run_until_parked();
        assert!(outgoing.try_recv().is_err(), "the call is still running");
        assert_eq!(bridge.sessions.borrow()["token"].calls.len(), 1);
        assert!(
            host.stopped.borrow().is_empty(),
            "an Idle report does not take control back"
        );

        open.send(()).unwrap();
        cx.run_until_parked();
        let done = reply(&mut outgoing);
        assert_eq!(done["id"], 1);
        assert_eq!(done["result"]["isError"], false);
        assert_eq!(done["result"]["content"][0]["text"], "done");
    }

    #[gpui::test]
    fn a_late_cancelled_report_leaves_the_next_turn_alone(cx: &mut TestAppContext) {
        let (bridge, host) = bridge(cx);
        add_session(&bridge, "token");
        let (open, tool) = GatedTool::new();
        bind_with_tool(&bridge, "token", tool);
        let (mut connection, mut outgoing) = connection(&bridge, "token").unwrap();
        cx.update(|cx| bridge.observe_cancels("token", 1, cx));
        cx.update(|cx| connection.handle_message(call(1, "bkpt_debug"), cx));
        cx.run_until_parked();
        cx.update(|cx| bridge.turn_ended("token", Some(&acp::StopReason::Cancelled), cx));
        cx.run_until_parked();
        assert!(outgoing.try_recv().is_err(), "the next turn's call keeps running");
        assert_eq!(bridge.sessions.borrow()["token"].calls.len(), 1);
        assert_eq!(
            host.stopped.borrow().len(),
            1,
            "the cancel already handed control back; the report does not again"
        );
        cx.update(|cx| bridge.turn_ended("token", Some(&acp::StopReason::Cancelled), cx));
        assert_eq!(
            host.stopped.borrow().len(),
            2,
            "a cancelled report with no cancel of ours hands control back"
        );
        assert_eq!(bridge.sessions.borrow()["token"].calls.len(), 1);

        open.send(()).unwrap();
        cx.run_until_parked();
        let done = reply(&mut outgoing);
        assert_eq!(done["result"]["content"][0]["text"], "done");
    }

    #[gpui::test]
    fn calls_beyond_the_cap_are_refused(cx: &mut TestAppContext) {
        let (bridge, _) = bridge(cx);
        add_session(&bridge, "token");
        let (started, _, tool) = WaitingTool::new(false);
        bind_with_tool(&bridge, "token", tool);
        let (mut connection, mut outgoing) = connection(&bridge, "token").unwrap();
        cx.update(|cx| {
            for id in 0..=MAX_CALLS as u64 {
                connection.handle_message(call(id, "bkpt_debug"), cx);
            }
        });
        cx.run_until_parked();
        assert_eq!(started.load(Ordering::SeqCst), MAX_CALLS);
        let refused = reply(&mut outgoing);
        assert_eq!(refused["id"], MAX_CALLS as u64);
        assert_eq!(refused["result"]["isError"], true);
        assert!(outgoing.try_recv().is_err());
    }

    struct FailingWriter;

    impl AsyncWrite for FailingWriter {
        fn poll_write(
            self: std::pin::Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
            _: &[u8],
        ) -> std::task::Poll<std::io::Result<usize>> {
            std::task::Poll::Ready(Err(std::io::ErrorKind::BrokenPipe.into()))
        }
        fn poll_flush(
            self: std::pin::Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Ready(Ok(()))
        }
        fn poll_close(
            self: std::pin::Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Ready(Ok(()))
        }
    }

    #[gpui::test]
    fn a_relay_whose_writer_failed_takes_no_more_requests(cx: &mut TestAppContext) {
        let (bridge, _) = bridge(cx);
        add_session(&bridge, "token");
        let (started, _, tool) = WaitingTool::new(false);
        bind_with_tool(&bridge, "token", tool);
        let (chunks_tx, chunks_rx) = mpsc::unbounded::<std::io::Result<Vec<u8>>>();
        cx.update(|cx| {
            serve_streams(chunks_rx.into_async_read(), FailingWriter, bridge.clone(), cx)
        });
        let line = |value: Value| {
            let mut bytes = value.to_string().into_bytes();
            bytes.push(b'\n');
            Ok(bytes)
        };
        chunks_tx
            .unbounded_send(line(json!({"session": "token"})))
            .unwrap();
        chunks_tx
            .unbounded_send(line(json!({"jsonrpc":"2.0","id":1,"method":"ping"})))
            .unwrap();
        cx.run_until_parked();
        assert!(
            bridge.sessions.borrow()["token"].relay.is_none(),
            "the connection closed when its replies could not be written"
        );
        assert!(
            chunks_tx.unbounded_send(line(call(2, "bkpt_debug"))).is_err(),
            "the relay's input is no longer read"
        );
        cx.run_until_parked();
        assert_eq!(started.load(Ordering::SeqCst), 0, "the tool never started");
    }

    #[gpui::test]
    fn ending_a_connected_session_answers_its_calls(cx: &mut TestAppContext) {
        let (bridge, _) = bridge(cx);
        add_session(&bridge, "token");
        let (_open, tool) = GatedTool::new();
        bind_with_tool(&bridge, "token", tool);
        let (mut connection, mut outgoing) = connection(&bridge, "token").unwrap();
        cx.update(|cx| connection.handle_message(call(1, "bkpt_debug"), cx));
        cx.run_until_parked();
        cx.update(|cx| bridge.end_session("token", cx));
        cx.run_until_parked();
        let ended = reply(&mut outgoing);
        assert_eq!(ended["id"], 1);
        assert_eq!(
            ended["result"]["content"][0]["text"],
            CancelReason::SessionEnded.text()
        );
    }

    struct SharedWriter(Arc<Mutex<Vec<u8>>>);

    impl AsyncWrite for SharedWriter {
        fn poll_write(
            self: std::pin::Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
            buffer: &[u8],
        ) -> std::task::Poll<std::io::Result<usize>> {
            self.0.lock().unwrap().extend_from_slice(buffer);
            std::task::Poll::Ready(Ok(buffer.len()))
        }
        fn poll_flush(
            self: std::pin::Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Ready(Ok(()))
        }
        fn poll_close(
            self: std::pin::Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Ready(Ok(()))
        }
    }

    #[gpui::test]
    fn a_request_split_around_a_reply_is_read_whole(cx: &mut TestAppContext) {
        let (bridge, _) = bridge(cx);
        add_session(&bridge, "token");
        let (chunks_tx, chunks_rx) = mpsc::unbounded::<std::io::Result<Vec<u8>>>();
        let written = Arc::new(Mutex::new(Vec::new()));
        let (incoming_tx, mut incoming_rx) = mpsc::channel(QUEUE_CAPACITY);
        let (outgoing_tx, outgoing_rx) = mpsc::channel(QUEUE_CAPACITY);
        let (_stop_tx, stop_rx) = oneshot::channel();
        cx.background_spawn(relay_lines(
            chunks_rx.into_async_read(),
            SharedWriter(written.clone()),
            incoming_tx,
            outgoing_tx.clone(),
            outgoing_rx,
            stop_rx,
            Arc::default(),
        ))
        .detach();
        let mut connection =
            Connection::accept(bridge.clone(), &json!({"session": "token"}), outgoing_tx).unwrap();

        let second = br#"{"jsonrpc":"2.0","id":"B","method":"ping"}"#;
        let (head, tail) = second.split_at(second.len() / 2);
        let mut first_chunk = br#"{"jsonrpc":"2.0","id":"A","method":"ping"}"#.to_vec();
        first_chunk.push(b'\n');
        first_chunk.extend_from_slice(head);
        chunks_tx.unbounded_send(Ok(first_chunk)).unwrap();
        cx.run_until_parked();
        let first = incoming_rx.try_recv().unwrap();
        assert_eq!(first["id"], "A");
        assert!(incoming_rx.try_recv().is_err(), "B is still arriving");

        cx.update(|cx| connection.handle_message(first, cx));
        cx.run_until_parked();
        let mut rest = tail.to_vec();
        rest.push(b'\n');
        chunks_tx.unbounded_send(Ok(rest)).unwrap();
        cx.run_until_parked();
        let second = incoming_rx.try_recv().unwrap();
        assert_eq!(second["id"], "B");
        cx.update(|cx| connection.handle_message(second, cx));
        cx.run_until_parked();

        let written = String::from_utf8(written.lock().unwrap().clone()).unwrap();
        let replies = written
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(replies.len(), 2, "{written}");
        assert_eq!(replies[0]["id"], "A");
        assert_eq!(replies[1]["id"], "B");
        assert!(replies.iter().all(|reply| reply["result"] == json!({})));
    }

    #[gpui::test]
    fn an_overlong_line_ends_the_relay(cx: &mut TestAppContext) {
        let (chunks_tx, chunks_rx) = mpsc::unbounded::<std::io::Result<Vec<u8>>>();
        let (incoming_tx, mut incoming_rx) = mpsc::channel::<Value>(QUEUE_CAPACITY);
        let (outgoing_tx, outgoing_rx) = mpsc::channel(QUEUE_CAPACITY);
        let (_stop_tx, stop_rx) = oneshot::channel();
        let finished = Arc::new(AtomicBool::new(false));
        cx.background_spawn({
            let finished = finished.clone();
            async move {
                relay_lines(
                    chunks_rx.into_async_read(),
                    SharedWriter(Arc::default()),
                    incoming_tx,
                    outgoing_tx,
                    outgoing_rx,
                    stop_rx,
                    Arc::default(),
                )
                .await;
                finished.store(true, Ordering::SeqCst);
            }
        })
        .detach();
        chunks_tx
            .unbounded_send(Ok(vec![b'x'; LINE_LIMIT + 1]))
            .unwrap();
        cx.run_until_parked();
        assert!(finished.load(Ordering::SeqCst));
        assert!(matches!(
            incoming_rx.try_recv(),
            Err(mpsc::TryRecvError::Closed)
        ));
    }

    #[gpui::test]
    async fn a_cancelled_stop_closes_open_prompts_and_answers(cx: &mut TestAppContext) {
        let thread = test_thread(cx).await;
        let (bridge, host) = bridge(cx);
        add_session(&bridge, "token");
        let guard = bind_thread(&bridge, "token", &thread, cx);
        let (_, dropped, tool) = WaitingTool::new(true);
        set_tool(&bridge, "token", DebugTool::NAME, tool);
        let (mut connection, mut outgoing) = connection(&bridge, "token").unwrap();
        cx.update(|cx| connection.handle_message(call(5, "bkpt_debug"), cx));
        cx.run_until_parked();

        let card = card_of(&bridge, "token", 5);
        assert!(card.0.starts_with("bkpt-studio-"));
        thread.read_with(cx, |thread, _| {
            let (_, call) = thread.tool_call(&card).expect("the prompt card");
            assert!(matches!(
                call.status(),
                acp_thread::ToolCallStatus::WaitingForConfirmation
            ));
        });
        assert_eq!(
            host.last_published().unwrap()[0].2,
            ExternalAgentState::Waiting,
            "an open Studio approval shows as waiting"
        );

        // As a v2 agent does mid-prompt: Idle with no reason, then Stop.
        thread.update(cx, |_, cx| {
            cx.emit(AcpThreadEvent::Stopped {
                activity_generation: 0,
                activity_duration: None,
                stop_reason: None,
            })
        });
        cx.run_until_parked();
        assert!(outgoing.try_recv().is_err(), "an Idle report leaves the call running");
        assert!(!dropped.load(Ordering::SeqCst));
        thread.update(cx, |thread, cx| thread.cancel(cx).detach());
        cx.run_until_parked();
        thread.read_with(cx, |thread, _| {
            let (_, call) = thread.tool_call(&card).expect("the prompt card");
            assert!(call.authorization_id().is_none(), "the prompt is closed");
            assert!(matches!(call.status(), acp_thread::ToolCallStatus::Canceled));
        });
        assert!(dropped.load(Ordering::SeqCst), "the call was cancelled");
        assert!(bridge.sessions.borrow()["token"].calls.is_empty());
        let cancelled = reply(&mut outgoing);
        assert_eq!(cancelled["id"], 5);
        assert_eq!(cancelled["result"]["isError"], true);
        assert_eq!(host.stopped.borrow().len(), 1);

        drop(connection);
        drop(guard);
        cx.run_until_parked();
        assert_eq!(host.ended.borrow().len(), 1);
        assert!(bridge.sessions.borrow().is_empty());
        assert_eq!(
            host.last_published(),
            Some(Vec::new()),
            "the badge leaves with the session"
        );
        drop(thread);
        cx.run_until_parked();
        assert_eq!(host.ended.borrow().len(), 1, "cleanup runs once");
    }

    #[gpui::test]
    async fn a_card_the_thread_cancelled_answers_its_call(cx: &mut TestAppContext) {
        let thread = test_thread(cx).await;
        let (bridge, host) = bridge(cx);
        add_session(&bridge, "token");
        let _guard = bind_thread(&bridge, "token", &thread, cx);
        let (_, dropped, tool) = WaitingTool::new(true);
        set_tool(&bridge, "token", DebugTool::NAME, tool);
        let (mut connection, mut outgoing) = connection(&bridge, "token").unwrap();
        cx.update(|cx| connection.handle_message(call(6, "bkpt_debug"), cx));
        cx.run_until_parked();
        let card = card_of(&bridge, "token", 6);

        thread.update(cx, |thread, cx| {
            thread.cancel_local_actions(RequestPermissionOutcome::Cancelled, cx)
        });
        cx.run_until_parked();
        thread.read_with(cx, |thread, _| {
            let (_, call) = thread.tool_call(&card).expect("the prompt card");
            assert!(call.authorization_id().is_none());
        });
        assert!(dropped.load(Ordering::SeqCst));
        let cancelled = reply(&mut outgoing);
        assert_eq!(cancelled["id"], 6);
        assert_eq!(
            cancelled["result"]["content"][0]["text"],
            CancelReason::TurnStopped.text()
        );
        assert!(outgoing.try_recv().is_err(), "exactly one reply");
        assert_eq!(
            host.stopped.borrow().len(),
            1,
            "control goes back to the engineer"
        );
    }

    #[gpui::test]
    async fn three_concurrent_calls_all_reply(cx: &mut TestAppContext) {
        let thread = test_thread(cx).await;
        let (bridge, _) = bridge(cx);
        add_session(&bridge, "token");
        let _guard = bind_thread(&bridge, "token", &thread, cx);
        let (_, _, prompting) = WaitingTool::new(true);
        let (open_bench, bench) = GatedTool::new();
        let (open_system, system) = GatedTool::new();
        set_tool(&bridge, "token", DebugTool::NAME, prompting);
        set_tool(&bridge, "token", BenchTool::NAME, bench);
        set_tool(&bridge, "token", SystemTool::NAME, system);
        let (mut connection, mut outgoing) = connection(&bridge, "token").unwrap();
        cx.update(|cx| {
            connection.handle_message(call(1, "bkpt_debug"), cx);
            connection.handle_message(call(2, "bkpt_bench"), cx);
            connection.handle_message(call(3, "bkpt_system"), cx);
        });
        cx.run_until_parked();
        let card = card_of(&bridge, "token", 1);

        open_bench.send(()).unwrap();
        open_system.send(()).unwrap();
        thread.update(cx, |thread, cx| {
            thread.authorize_tool_call(
                card,
                SelectedPermissionOutcome::new(
                    acp::PermissionOptionId::new("allow"),
                    acp::PermissionOptionKind::AllowOnce,
                ),
                cx,
            )
        });
        cx.run_until_parked();

        let mut answered = replies(&mut outgoing);
        answered.sort_by_key(|reply| reply["id"].as_u64());
        assert_eq!(answered.len(), 3, "{answered:?}");
        for (reply, (id, text)) in answered
            .iter()
            .zip([(1, "approved"), (2, "done"), (3, "done")])
        {
            assert_eq!(reply["id"], id);
            assert_eq!(reply["result"]["isError"], false);
            assert_eq!(reply["result"]["content"][0]["text"], text);
        }
        assert!(bridge.sessions.borrow()["token"].calls.is_empty());
    }

    #[gpui::test]
    async fn a_lost_connection_ends_the_session(cx: &mut TestAppContext) {
        let thread = test_thread(cx).await;
        let (bridge, host) = bridge(cx);
        add_session(&bridge, "token");
        let _guard = bind_thread(&bridge, "token", &thread, cx);
        let (_open, tool) = GatedTool::new();
        set_tool(&bridge, "token", DebugTool::NAME, tool);
        let (mut connection, mut outgoing) = connection(&bridge, "token").unwrap();
        cx.update(|cx| connection.handle_message(call(1, "bkpt_debug"), cx));
        cx.run_until_parked();
        thread.update(cx, |_, cx| cx.emit(AcpThreadEvent::ConnectionLost));
        cx.run_until_parked();
        let ended = reply(&mut outgoing);
        assert_eq!(ended["result"]["content"][0]["text"], CancelReason::SessionEnded.text());
        assert!(bridge.sessions.borrow().is_empty());
        assert_eq!(host.ended.borrow().len(), 1);
        cx.update(|cx| connection.handle_message(call(2, "bkpt_debug"), cx));
        let refused = reply(&mut outgoing);
        assert_eq!(refused["result"]["content"][0]["text"], "The agent session has ended");
    }

    #[gpui::test]
    async fn an_approval_after_the_workspace_became_restricted_is_not_passed_on(
        cx: &mut TestAppContext,
    ) {
        let thread = test_thread(cx).await;
        let (bridge, host) = bridge(cx);
        add_session(&bridge, "token");
        let _guard = bind_thread(&bridge, "token", &thread, cx);
        let (_, dropped, tool) = WaitingTool::new(true);
        set_tool(&bridge, "token", DebugTool::NAME, tool);
        let (mut connection, mut outgoing) = connection(&bridge, "token").unwrap();
        cx.update(|cx| connection.handle_message(call(1, "bkpt_debug"), cx));
        cx.run_until_parked();
        let card = card_of(&bridge, "token", 1);
        host.restricted.set(true);
        thread.update(cx, |thread, cx| {
            thread.authorize_tool_call(
                card.clone(),
                SelectedPermissionOutcome::new(
                    acp::PermissionOptionId::new("allow"),
                    acp::PermissionOptionKind::AllowOnce,
                ),
                cx,
            )
        });
        cx.run_until_parked();
        let refused = reply(&mut outgoing);
        assert_eq!(refused["result"]["isError"], true);
        assert_eq!(refused["result"]["content"][0]["text"], RESTRICTED_MESSAGE);
        assert!(dropped.load(Ordering::SeqCst));
        thread.read_with(cx, |thread, _| {
            let (_, call) = thread.tool_call(&card).expect("the prompt card");
            assert!(matches!(call.status(), acp_thread::ToolCallStatus::Failed));
        });
    }

    #[gpui::test]
    fn a_session_gets_a_badge_from_its_first_call_until_it_ends(cx: &mut TestAppContext) {
        let (bridge, host) = bridge(cx);
        add_session(&bridge, "token");
        let (open, tool) = GatedTool::new();
        bind_with_tool(&bridge, "token", tool);
        cx.update(|cx| bridge.refresh_session_pills("token", cx));
        assert!(
            host.published.borrow().is_empty(),
            "nothing is pushed before a session has a badge"
        );
        let (mut connection, _outgoing) = connection(&bridge, "token").unwrap();
        cx.update(|cx| connection.handle_message(call(1, "bkpt_debug"), cx));
        cx.run_until_parked();
        assert_eq!(
            host.last_published(),
            Some(vec![(
                "agent:session".into(),
                "Test Agent".into(),
                ExternalAgentState::Generating,
                1
            )])
        );
        let pushes = host.published.borrow().len();
        cx.update(|cx| bridge.refresh_session_pills("token", cx));
        assert_eq!(
            host.published.borrow().len(),
            pushes,
            "nothing changed, nothing pushed"
        );

        open.send(()).unwrap();
        cx.run_until_parked();
        assert_eq!(
            host.last_published().unwrap()[0].2,
            ExternalAgentState::Idle
        );

        cx.update(|cx| bridge.end_session("token", cx));
        assert_eq!(host.last_published(), Some(Vec::new()));
    }
}
