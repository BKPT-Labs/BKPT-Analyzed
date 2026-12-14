// SPDX-License-Identifier: GPL-3.0-or-later
//! ViewAlyzer's capture controls in the IDE, for Zed's own agent loop. Every
//! action goes through the project's capture owner, the same as the capture
//! toolbar's controls.
use agent::{AgentTool, ToolCallEventStream, ToolInput, ToolPermissionContext};
use agent_client_protocol::v2::schema as acp;
use bkpt_host::{AgentViewAlyzerAction, CheckedFile, LOG_TAIL_DEFAULT, LOG_TAIL_LIMIT};
use futures::FutureExt as _;
use gpui::{App, EntityId, SharedString, Task};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

const PATH_LIMIT: usize = 1024;

/// Drive ViewAlyzer in the IDE: its capture toolbar and the ViewAlyzer
/// Traces, Timeline and Log views. Call status first. start records with the
/// chosen capture settings (set_config chooses a .vacf or .vacfg file), stop
/// saves the recording, and status then names it. open_recording opens a
/// saved .vadb. hold, follow and fit move the time view; debug_mode is the
/// toolbar's Live / Debug Follow switch; log reads the ViewAlyzer Log. Paths are
/// relative to the project folder, or absolute inside it or the last
/// recording's folder. Load the bkpt-viewalyzer skill first.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewAlyzerInput {
    pub operation: ViewAlyzerOperation,
    /// open_recording: the .vadb file. set_config: the .vacf or .vacfg file.
    pub path: Option<String>,
    /// Required by debug_mode: true for Debug Follow, false for Live recording.
    pub enabled: Option<bool>,
    /// Required by log: system or user, the two tabs of the ViewAlyzer Log.
    pub source: Option<LogSource>,
    /// log only: how many of the newest lines, 1 to 200 (default 50).
    pub tail: Option<usize>,
    /// configure: exact set of project roles to record.
    pub roles: Option<Vec<String>>,
    /// configure: reset the whole target before each Live recording.
    pub reset_board: Option<bool>,
    /// start: automatically stop each source after this many milliseconds of acquisition and return the saved paths.
    pub duration_ms: Option<u32>,
    /// query: role of the recording, required in multi-core mode.
    pub core_role: Option<String>,
    /// query: tasks, channels, or statistics.
    pub query: Option<QueryKind>,
    /// tasks or channels query: next catalog offset.
    pub offset: Option<usize>,
    /// statistics query: channel actor ID returned by channels.
    pub channel: Option<i64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ViewAlyzerOperation {
    Status,
    Configure,
    Query,
    Start,
    Stop,
    Hold,
    Follow,
    OpenRecording,
    SetConfig,
    DebugMode,
    Fit,
    Log,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum QueryKind { Tasks, Channels, Statistics }

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LogSource {
    System,
    User,
}

fn checked_path(path: &Option<String>) -> Result<String, String> {
    match path {
        Some(text) if !text.trim().is_empty() && text.len() <= PATH_LIMIT && !text.chars().any(char::is_control) => {
            Ok(text.clone())
        }
        Some(_) => Err(format!("path must be 1 to {PATH_LIMIT} bytes of plain text")),
        None => Err("This operation requires path".into()),
    }
}

/// What a validated input asks for. A file is checked by the host before
/// anything is asked or run.
#[derive(Clone, Debug, PartialEq)]
enum Asked {
    Ready(AgentViewAlyzerAction),
    File { given: String, recording: bool },
}

impl ViewAlyzerInput {
    fn validate(&self) -> Result<Asked, String> {
        let given = [
            ("path", self.path.is_some()),
            ("enabled", self.enabled.is_some()),
            ("source", self.source.is_some()),
            ("tail", self.tail.is_some()),
            ("roles", self.roles.is_some()), ("reset_board", self.reset_board.is_some()),
            ("duration_ms", self.duration_ms.is_some()), ("core_role", self.core_role.is_some()),
            ("query", self.query.is_some()), ("offset", self.offset.is_some()), ("channel", self.channel.is_some()),
        ];
        let takes: &[&str] = match self.operation {
            ViewAlyzerOperation::OpenRecording | ViewAlyzerOperation::SetConfig => &["path"],
            ViewAlyzerOperation::DebugMode => &["enabled"],
            ViewAlyzerOperation::Log => &["source", "tail"],
            ViewAlyzerOperation::Configure => &["roles", "reset_board"],
            ViewAlyzerOperation::Start => &["duration_ms"],
            ViewAlyzerOperation::Query if self.query == Some(QueryKind::Statistics) => &["core_role", "query", "channel"],
            ViewAlyzerOperation::Query => &["core_role", "query", "offset"],
            _ => &[],
        };
        let extra: Vec<&str> =
            given.into_iter().filter(|(name, given)| *given && !takes.contains(name)).map(|(name, _)| name).collect();
        if !extra.is_empty() {
            let operation = serde_json::to_value(self.operation).ok();
            let operation = operation.as_ref().and_then(serde_json::Value::as_str).unwrap_or("this operation");
            return Err(format!("{operation} does not take {}", extra.join(", ")));
        }
        Ok(Asked::Ready(match self.operation {
            ViewAlyzerOperation::Status => AgentViewAlyzerAction::Status,
            ViewAlyzerOperation::Configure => {
                if self.roles.is_none() && self.reset_board.is_none() { return Err("configure needs roles or reset_board".into()); }
                AgentViewAlyzerAction::Configure { roles: self.roles.clone(), reset_board: self.reset_board }
            }
            ViewAlyzerOperation::Query => {
                use bkpt_host::TraceQuery;
                let offset = self.offset.unwrap_or(0);
                let query = match self.query.ok_or("query requires tasks, channels or statistics")? {
                    QueryKind::Tasks => TraceQuery::Tasks { offset },
                    QueryKind::Channels => TraceQuery::Channels { offset },
                    QueryKind::Statistics => TraceQuery::Statistics { channel: self.channel.ok_or("statistics requires channel")? },
                };
                AgentViewAlyzerAction::Query { role: self.core_role.clone(), query }
            }
            ViewAlyzerOperation::Start => match self.duration_ms {
                None => AgentViewAlyzerAction::Start,
                Some(ms @ 1..=3_600_000) => AgentViewAlyzerAction::RecordFor(ms),
                Some(_) => return Err("duration_ms must be between 1 and 3600000".into()),
            },
            ViewAlyzerOperation::Stop => AgentViewAlyzerAction::Stop,
            ViewAlyzerOperation::Hold => AgentViewAlyzerAction::Hold,
            ViewAlyzerOperation::Follow => AgentViewAlyzerAction::Follow,
            ViewAlyzerOperation::Fit => AgentViewAlyzerAction::Fit,
            ViewAlyzerOperation::OpenRecording => {
                return Ok(Asked::File { given: checked_path(&self.path)?, recording: true });
            }
            ViewAlyzerOperation::SetConfig => {
                return Ok(Asked::File { given: checked_path(&self.path)?, recording: false });
            }
            ViewAlyzerOperation::DebugMode => {
                AgentViewAlyzerAction::DebugMode(self.enabled.ok_or("debug_mode requires enabled: true or false")?)
            }
            ViewAlyzerOperation::Log => {
                let source = self.source.ok_or("log requires source: system or user")?;
                let tail = self.tail.unwrap_or(LOG_TAIL_DEFAULT);
                if !(1..=LOG_TAIL_LIMIT).contains(&tail) {
                    return Err(format!("tail must be 1 to {LOG_TAIL_LIMIT}"));
                }
                AgentViewAlyzerAction::Log { user: source == LogSource::User, tail }
            }
        }))
    }
}

/// What a permission rule is matched against, and what the engineer is
/// asked before an action that records, chooses settings or hands the probe
/// to the debugger. `None` for an action that is asked about never.
fn question(action: &AgentViewAlyzerAction) -> Option<String> {
    match action {
        AgentViewAlyzerAction::Configure { roles, reset_board } => Some(format!("Change ViewAlyzer recording settings? {}. {}.",
            roles.as_ref().map(|r| format!("Record roles {}", r.join(", "))).unwrap_or_else(|| "Keep selected sources".into()),
            match reset_board { Some(true) => "Reset the whole device at Live start", Some(false) => "Attach without reset", None => "Keep current reset policy" })),
        AgentViewAlyzerAction::RecordFor(ms) => Some(format!("Record selected sources for {ms} ms with the current target reset policy?")),
        AgentViewAlyzerAction::Start => {
            Some("Start a ViewAlyzer capture with the chosen capture settings? It holds the capture probe until it stops.".into())
        }
        AgentViewAlyzerAction::SetConfig(file) => {
            Some(format!("Use {} as this project's ViewAlyzer capture settings?", file.path.display()))
        }
        AgentViewAlyzerAction::DebugMode(true) => Some(
            "Switch ViewAlyzer to Debug Follow? The debugger collects trace at each halt."
                .into(),
        ),
        AgentViewAlyzerAction::DebugMode(false) => {
            Some("Switch ViewAlyzer to Live? Active debugger captures will finish.".into())
        }
        _ => None,
    }
}

fn words(action: &AgentViewAlyzerAction) -> Vec<String> {
    match action {
        AgentViewAlyzerAction::Status => vec!["status".into()],
        AgentViewAlyzerAction::Configure { roles, reset_board } => {
            let mut words = vec!["configure".into()];
            words.extend(roles.iter().flatten().cloned());
            if let Some(reset) = reset_board { words.push(format!("reset_board={reset}")); }
            words
        }
        AgentViewAlyzerAction::Query { role, .. } => std::iter::once("query".into()).chain(role.iter().cloned()).collect(),
        AgentViewAlyzerAction::RecordFor(ms) => vec!["start".into(), ms.to_string()],
        AgentViewAlyzerAction::Start => vec!["start".into()],
        AgentViewAlyzerAction::Stop => vec!["stop".into()],
        AgentViewAlyzerAction::Hold => vec!["hold".into()],
        AgentViewAlyzerAction::Follow => vec!["follow".into()],
        AgentViewAlyzerAction::Fit => vec!["fit".into()],
        AgentViewAlyzerAction::OpenRecording(file) => vec!["open_recording".into(), file.path.display().to_string()],
        AgentViewAlyzerAction::SetConfig(file) => vec!["set_config".into(), file.path.display().to_string()],
        AgentViewAlyzerAction::DebugMode(enabled) => vec!["debug_mode".into(), enabled.to_string()],
        AgentViewAlyzerAction::Log { user, .. } => vec!["log".into(), if *user { "user" } else { "system" }.into()],
    }
}

/// The ViewAlyzer the tool drives: the project's capture owner, or a fake in tests.
pub(crate) trait ViewAlyzer: Send + Sync + 'static {
    fn recording_selection(&self, cx: &App) -> Result<String, String>;
    /// The file the agent named, as it resolves inside the project.
    fn check_file(&self, given: &str, recording: bool, cx: &mut App) -> Result<Task<Result<CheckedFile, String>>, String>;
    fn run(&self, action: AgentViewAlyzerAction, cx: &mut App) -> Result<Task<Result<String, String>>, String>;
}

struct ProjectViewAlyzer(EntityId);

impl ViewAlyzer for ProjectViewAlyzer {
    fn recording_selection(&self, cx: &App) -> Result<String, String> { bkpt_host::agent_recording_selection(self.0, cx) }

    fn check_file(&self, given: &str, recording: bool, cx: &mut App) -> Result<Task<Result<CheckedFile, String>>, String> {
        bkpt_host::agent_viewalyzer_file(self.0, given, recording, cx)
    }

    fn run(&self, action: AgentViewAlyzerAction, cx: &mut App) -> Result<Task<Result<String, String>>, String> {
        bkpt_host::agent_viewalyzer(self.0, action, cx)
    }
}

pub(crate) struct ViewAlyzerTool {
    viewalyzer: Box<dyn ViewAlyzer>,
}

impl ViewAlyzerTool {
    pub(crate) fn new(project: EntityId) -> Self {
        Self { viewalyzer: Box::new(ProjectViewAlyzer(project)) }
    }
}

impl AgentTool for ViewAlyzerTool {
    type Input = ViewAlyzerInput;
    type Output = String;
    const NAME: &'static str = "bkpt_viewalyzer";
    fn kind() -> acp::ToolKind {
        acp::ToolKind::Execute
    }
    fn allow_in_restricted_mode() -> bool {
        false
    }
    fn initial_title(&self, input: Result<Self::Input, serde_json::Value>, _: &mut App) -> SharedString {
        match input.map(|input| input.operation) {
            Ok(ViewAlyzerOperation::Configure) => "Choose recording cores and reset policy".into(),
            Ok(ViewAlyzerOperation::Query) => "Query a ViewAlyzer recording".into(),
            Ok(ViewAlyzerOperation::Status) => "Read ViewAlyzer".into(),
            Ok(ViewAlyzerOperation::Start) => "Start a ViewAlyzer capture".into(),
            Ok(ViewAlyzerOperation::Stop) => "Stop the ViewAlyzer capture".into(),
            Ok(ViewAlyzerOperation::Hold) => "Hold the ViewAlyzer view".into(),
            Ok(ViewAlyzerOperation::Follow) => "Follow the ViewAlyzer capture".into(),
            Ok(ViewAlyzerOperation::OpenRecording) => "Open a ViewAlyzer recording".into(),
            Ok(ViewAlyzerOperation::SetConfig) => "Choose ViewAlyzer capture settings".into(),
            Ok(ViewAlyzerOperation::DebugMode) => "Switch ViewAlyzer recording mode".into(),
            Ok(ViewAlyzerOperation::Fit) => "Fit the ViewAlyzer time view".into(),
            Ok(ViewAlyzerOperation::Log) => "Read the ViewAlyzer Log".into(),
            Err(_) => "Use ViewAlyzer".into(),
        }
    }
    fn run(
        self: Arc<Self>,
        input: ToolInput<Self::Input>,
        event_stream: ToolCallEventStream,
        cx: &mut App,
    ) -> Task<Result<String, String>> {
        cx.spawn(async move |cx| {
            let input = input.recv().await.map_err(|error| error.to_string())?;
            let action = match input.validate()? {
                Asked::Ready(action) => action,
                Asked::File { given, recording } => {
                    // Rules and the question see the file as it resolves, never an alias the agent typed.
                    let file = cx.update(|cx| self.viewalyzer.check_file(&given, recording, cx))?.await?;
                    if recording { AgentViewAlyzerAction::OpenRecording(file) } else { AgentViewAlyzerAction::SetConfig(file) }
                }
            };
            // A tool the engineer denied in settings stays denied for reads too.
            let mut words = words(&action);
            let selection = if matches!(action, AgentViewAlyzerAction::Start | AgentViewAlyzerAction::RecordFor(_)) {
                let selection = cx.update(|cx| self.viewalyzer.recording_selection(cx))?;
                words.push(selection.clone());
                Some(selection)
            } else { None };
            let context = ToolPermissionContext::new(Self::NAME, words);
            cx.update(|cx| crate::reject_writer_denial(&context, cx))?;
            if let Some(question) = question(&action).filter(|_| cx.update(|cx| crate::asks_first(&context, cx))) {
                let decision = cx.update(|cx| {
                    let question = selection.as_ref().map_or(question.clone(), |plan| format!("{question}\n{plan}"));
                    event_stream.prompt_for_decision(Some(question), None, crate::writer_choices(), cx)
                });
                let decision = futures::select! {
                    decision = decision.fuse() => decision.map_err(|error| error.to_string())?,
                    _ = event_stream.cancelled_by_user().fuse() => {
                        return Err("The turn was stopped before the engineer answered".into());
                    }
                };
                if decision.0.as_ref() != "allow" {
                    return Err("The engineer declined this ViewAlyzer action".into());
                }
                cx.update(|cx| crate::reject_writer_denial(&context, cx))?;
            }
            let work = cx.update(|cx| {
                if let Some(expected) = selection {
                    if self.viewalyzer.recording_selection(cx)? != expected { return Err("Recording selection changed. Check the sources and request start again.".into()); }
                }
                self.viewalyzer.run(action, cx)
            })?;
            work.await
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{Asked, LogSource, ViewAlyzer, ViewAlyzerInput, ViewAlyzerOperation, ViewAlyzerTool, question, words};
    use agent::{AgentTool as _, ToolCallEventStream, ToolInput};
    use agent_client_protocol::v2::schema as acp;
    use agent_settings::AgentSettings;
    use bkpt_host::{AgentViewAlyzerAction, CheckedFile};
    use gpui::{App, Task, TestAppContext};
    use serde_json::json;
    use settings::Settings as _;
    use std::{
        path::PathBuf,
        sync::{Arc, Mutex},
    };

    fn input(operation: ViewAlyzerOperation) -> ViewAlyzerInput {
        ViewAlyzerInput { operation, path: None, enabled: None, source: None, tail: None, roles: None, reset_board: None, duration_ms: None, core_role: None, query: None, channel: None, offset: None }
    }

    fn checked(path: &str) -> CheckedFile {
        CheckedFile { path: PathBuf::from("project").join(path), root: PathBuf::from("project") }
    }

    #[test]
    fn inputs_are_checked_before_anything_runs() {
        let path = |operation, path: &str| ViewAlyzerInput { path: Some(path.into()), ..input(operation) };
        let log = |source, tail| ViewAlyzerInput { source, tail, ..input(ViewAlyzerOperation::Log) };
        let ready = |action| Ok(Asked::Ready(action));
        let file = |given: &str, recording| Ok(Asked::File { given: given.into(), recording });
        let cases: Vec<(ViewAlyzerInput, Result<Asked, ()>)> = vec![
            (input(ViewAlyzerOperation::Status), ready(AgentViewAlyzerAction::Status)),
            (input(ViewAlyzerOperation::Start), ready(AgentViewAlyzerAction::Start)),
            (input(ViewAlyzerOperation::Stop), ready(AgentViewAlyzerAction::Stop)),
            (input(ViewAlyzerOperation::Fit), ready(AgentViewAlyzerAction::Fit)),
            (path(ViewAlyzerOperation::Status, "a.vadb"), Err(())),
            (ViewAlyzerInput { tail: Some(5), ..input(ViewAlyzerOperation::Stop) }, Err(())),
            (path(ViewAlyzerOperation::OpenRecording, ".va/trace/a.vadb"), file(".va/trace/a.vadb", true)),
            (input(ViewAlyzerOperation::OpenRecording), Err(())),
            (path(ViewAlyzerOperation::OpenRecording, " "), Err(())),
            (path(ViewAlyzerOperation::OpenRecording, "a\n.vadb"), Err(())),
            (path(ViewAlyzerOperation::OpenRecording, &"x".repeat(1025)), Err(())),
            (path(ViewAlyzerOperation::SetConfig, "capture.vacf"), file("capture.vacf", false)),
            (ViewAlyzerInput { enabled: Some(true), ..path(ViewAlyzerOperation::SetConfig, "capture.vacf") }, Err(())),
            (ViewAlyzerInput { enabled: Some(false), ..input(ViewAlyzerOperation::DebugMode) }, ready(AgentViewAlyzerAction::DebugMode(false))),
            (input(ViewAlyzerOperation::DebugMode), Err(())),
            (log(Some(LogSource::System), None), ready(AgentViewAlyzerAction::Log { user: false, tail: 50 })),
            (log(Some(LogSource::User), Some(200)), ready(AgentViewAlyzerAction::Log { user: true, tail: 200 })),
            (log(Some(LogSource::User), Some(1)), ready(AgentViewAlyzerAction::Log { user: true, tail: 1 })),
            (log(Some(LogSource::User), Some(0)), Err(())),
            (log(Some(LogSource::User), Some(201)), Err(())),
            (log(None, Some(10)), Err(())),
            (ViewAlyzerInput { source: Some(LogSource::User), ..input(ViewAlyzerOperation::Hold) }, Err(())),
        ];
        for (index, (given, expected)) in cases.into_iter().enumerate() {
            assert_eq!(given.validate().map_err(|_| ()), expected, "case {index}");
        }
        assert!(serde_json::from_value::<ViewAlyzerInput>(json!({"operation": "zoom"})).is_err());
        assert!(serde_json::from_value::<ViewAlyzerInput>(json!({"operation": "status", "cursor": 5})).is_err());
        assert!(serde_json::from_value::<ViewAlyzerInput>(json!({"operation": "log", "source": "debug"})).is_err());
        assert!(serde_json::from_value::<ViewAlyzerInput>(json!({"operation": "open_recording", "path": "a.vadb"})).is_ok());
        let refused = ViewAlyzerInput { tail: Some(5), ..input(ViewAlyzerOperation::Stop) }.validate();
        assert_eq!(refused, Err("stop does not take tail".into()));
    }

    #[test]
    fn validates_recording_sources_duration_and_queries() {
        let parse = |v| serde_json::from_value::<ViewAlyzerInput>(v).unwrap().validate();
        assert!(matches!(parse(json!({"operation":"start","duration_ms":2000})), Ok(Asked::Ready(AgentViewAlyzerAction::RecordFor(2000)))));
        assert!(parse(json!({"operation":"start","duration_ms":0})).is_err());
        assert!(parse(json!({"operation":"configure","roles":["worker"],"reset_board":true})).is_ok());
        assert!(parse(json!({"operation":"configure"})).is_err());
        assert!(parse(json!({"operation":"query","query":"statistics","channel":2,"core_role":"worker"})).is_ok());
        assert!(parse(json!({"operation":"query","query":"statistics"})).is_err());
        assert!(parse(json!({"operation":"query","query":"tasks","channel":2})).is_err());
    }

    #[test]
    fn only_recording_settings_and_debug_mode_ask_first() {
        for asks in [
            AgentViewAlyzerAction::Start,
            AgentViewAlyzerAction::SetConfig(checked("capture.vacf")),
            AgentViewAlyzerAction::DebugMode(true),
            AgentViewAlyzerAction::DebugMode(false),
        ] {
            assert!(question(&asks).is_some(), "{asks:?}");
        }
        for runs in [
            AgentViewAlyzerAction::Status,
            AgentViewAlyzerAction::Stop,
            AgentViewAlyzerAction::Hold,
            AgentViewAlyzerAction::Follow,
            AgentViewAlyzerAction::Fit,
            AgentViewAlyzerAction::OpenRecording(checked("a.vadb")),
            AgentViewAlyzerAction::Log { user: false, tail: 50 },
        ] {
            assert!(question(&runs).is_none(), "{runs:?}");
        }
        assert!(!format!("{:?}", question(&AgentViewAlyzerAction::Start)).contains('\u{2014}'));
    }

    #[derive(Default)]
    struct FakeViewAlyzer {
        calls: Mutex<Vec<AgentViewAlyzerAction>>,
    }

    impl ViewAlyzer for Arc<FakeViewAlyzer> {
        fn recording_selection(&self, _: &App) -> Result<String, String> { Ok("selected test recording".into()) }

        /// Resolves `..` the way the host does, so an alias names its file.
        fn check_file(&self, given: &str, _: bool, _: &mut App) -> Result<Task<Result<CheckedFile, String>>, String> {
            let mut parts: Vec<&str> = Vec::new();
            for part in given.split('/') {
                if part == ".." { parts.pop(); } else { parts.push(part); }
            }
            Ok(Task::ready(Ok(checked(&parts.join("/")))))
        }

        fn run(&self, action: AgentViewAlyzerAction, _: &mut App) -> Result<Task<Result<String, String>>, String> {
            self.calls.lock().map_err(|error| error.to_string())?.push(action.clone());
            Ok(Task::ready(Ok(format!("did {action:?}"))))
        }
    }

    fn init(permissions: settings::ToolPermissionMode, cx: &mut TestAppContext) {
        cx.update(|cx| {
            if !cx.has_global::<settings::SettingsStore>() {
                let store = settings::SettingsStore::test(cx);
                cx.set_global(store);
            }
            let mut settings = AgentSettings::get_global(cx).clone();
            settings.tool_permissions.default = permissions;
            AgentSettings::override_global(settings, cx);
        });
    }

    fn tool(viewalyzer: &Arc<FakeViewAlyzer>) -> Arc<ViewAlyzerTool> {
        Arc::new(ViewAlyzerTool { viewalyzer: Box::new(viewalyzer.clone()) })
    }

    fn calls(viewalyzer: &FakeViewAlyzer) -> usize {
        viewalyzer.calls.lock().map(|calls| calls.len()).unwrap_or_default()
    }

    fn answer(option: &str) -> acp_thread::SelectedPermissionOutcome {
        let kind = if option == "allow" { acp::PermissionOptionKind::AllowOnce } else { acp::PermissionOptionKind::RejectOnce };
        acp_thread::SelectedPermissionOutcome::new(acp::PermissionOptionId::new(option), kind)
    }

    #[gpui::test]
    async fn a_capture_starts_only_once_the_engineer_allows_it(cx: &mut TestAppContext) {
        init(settings::ToolPermissionMode::Confirm, cx);
        let viewalyzer = Arc::new(FakeViewAlyzer::default());
        for read in [input(ViewAlyzerOperation::Status), input(ViewAlyzerOperation::Stop)] {
            let (stream, _events) = ToolCallEventStream::test();
            let result = cx.update(|cx| tool(&viewalyzer).run(ToolInput::resolved(read), stream, cx)).await;
            assert!(result.is_ok(), "{result:?}");
        }
        assert_eq!(calls(&viewalyzer), 2);

        let (stream, mut events) = ToolCallEventStream::test();
        let running = cx.update(|cx| tool(&viewalyzer).run(ToolInput::resolved(input(ViewAlyzerOperation::Start)), stream, cx));
        let prompt = events.expect_authorization().await;
        assert_eq!(calls(&viewalyzer), 2, "nothing runs before the engineer answers");
        prompt.response.send(answer("deny")).ok();
        assert!(running.await.expect_err("declined").contains("declined"));
        assert_eq!(calls(&viewalyzer), 2);

        let (stream, mut events) = ToolCallEventStream::test();
        let running = cx.update(|cx| tool(&viewalyzer).run(ToolInput::resolved(input(ViewAlyzerOperation::Start)), stream, cx));
        events.expect_authorization().await.response.send(answer("allow")).ok();
        assert_eq!(running.await, Ok("did Start".into()));

        // Settings that allow the tool stand in for the engineer's click.
        init(settings::ToolPermissionMode::Allow, cx);
        let (stream, _events) = ToolCallEventStream::test();
        let given = ViewAlyzerInput { enabled: Some(true), ..input(ViewAlyzerOperation::DebugMode) };
        let switched = cx.update(|cx| tool(&viewalyzer).run(ToolInput::resolved(given), stream, cx)).await;
        assert_eq!(switched, Ok("did DebugMode(true)".into()));

        // A denial in settings holds for reads too.
        init(settings::ToolPermissionMode::Deny, cx);
        let (stream, _events) = ToolCallEventStream::test();
        let refused = cx.update(|cx| tool(&viewalyzer).run(ToolInput::resolved(input(ViewAlyzerOperation::Status)), stream, cx)).await;
        assert!(refused.is_err());
        assert_eq!(calls(&viewalyzer), 4);
    }

    #[gpui::test]
    async fn stopping_the_turn_ends_an_open_prompt(cx: &mut TestAppContext) {
        init(settings::ToolPermissionMode::Confirm, cx);
        let viewalyzer = Arc::new(FakeViewAlyzer::default());
        let (stream, mut events, mut stop) = ToolCallEventStream::test_with_cancellation();
        let given = ViewAlyzerInput { path: Some("capture.vacf".into()), ..input(ViewAlyzerOperation::SetConfig) };
        let running = cx.update(|cx| tool(&viewalyzer).run(ToolInput::resolved(given), stream, cx));
        let _prompt = events.expect_authorization().await;
        ToolCallEventStream::signal_cancellation_with_sender(&mut stop);
        assert!(running.await.expect_err("stopped while asking").contains("stopped"));
        assert_eq!(calls(&viewalyzer), 0);
    }

    #[test]
    fn rules_see_the_resolved_file() {
        let file = checked("capture.vacf");
        let shown = file.path.display().to_string();
        assert_eq!(words(&AgentViewAlyzerAction::SetConfig(file)), ["set_config".to_owned(), shown]);
    }

    #[gpui::test]
    async fn a_deny_rule_on_a_file_holds_for_an_alias(cx: &mut TestAppContext) {
        init(settings::ToolPermissionMode::Allow, cx);
        cx.update(|cx| {
            let mut settings = AgentSettings::get_global(cx).clone();
            let rules = agent_settings::ToolRules {
                always_deny: agent_settings::CompiledRegex::new(r"secret\.vacf", false).into_iter().collect(),
                ..Default::default()
            };
            settings.tool_permissions.tools.insert(ViewAlyzerTool::NAME.into(), rules);
            AgentSettings::override_global(settings, cx);
        });
        let viewalyzer = Arc::new(FakeViewAlyzer::default());
        for given in ["secret.vacf", "sub/../secret.vacf"] {
            let (stream, _events) = ToolCallEventStream::test();
            let request = ViewAlyzerInput { path: Some(given.into()), ..input(ViewAlyzerOperation::SetConfig) };
            let refused = cx.update(|cx| tool(&viewalyzer).run(ToolInput::resolved(request), stream, cx)).await;
            assert!(refused.is_err(), "{given}");
        }
        let (stream, _events) = ToolCallEventStream::test();
        let request = ViewAlyzerInput { path: Some("sub/../capture.vacf".into()), ..input(ViewAlyzerOperation::SetConfig) };
        let allowed = cx.update(|cx| tool(&viewalyzer).run(ToolInput::resolved(request), stream, cx)).await;
        assert!(allowed.is_ok_and(|reply| reply.contains("capture.vacf")));
        assert_eq!(calls(&viewalyzer), 1);
    }
}
