// SPDX-License-Identifier: GPL-3.0-or-later
//! The debug workbench's views for Zed's own agent loop, through the same
//! methods the Views menu, the tab strip and tab drops use.
use agent::{AgentTool, ToolCallEventStream, ToolInput, ToolPermissionContext};
use agent_client_protocol::v2::schema as acp;
use bkpt_host::{AgentViewsAction, CorePresentation};
use gpui::{App, EntityId, SharedString, Task};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

const TITLE_LIMIT: usize = 128;

/// Arrange the debug workbench's views, named by their titles in the Views
/// menu. list shows each view: available, open, shown and its tab group.
/// open shows a view without taking keyboard focus; mode selected,
/// side-by-side or stacked sets how an inspection view shows cores. close
/// is the engineer closing its tab: closing Instruments or Traces stops
/// their watches. show makes an open view the shown tab of its group. dock puts
/// view in the tab group of with. reset_layout restores the default layout.
/// Placement is only these: this tool cannot split a view to an edge of the
/// window, move a whole tab group or resize.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewsInput {
    pub operation: ViewsOperation,
    /// Required by open, close, show and dock: a view title as list reports it.
    pub view: Option<String>,
    /// open only: selected, side-by-side or stacked.
    pub mode: Option<String>,
    /// Required by dock: the view whose tab group view joins.
    pub with: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ViewsOperation {
    List,
    Open,
    Close,
    Show,
    Dock,
    ResetLayout,
}

fn checked_title(value: &Option<String>, name: &str) -> Result<String, String> {
    match value {
        Some(text) if !text.trim().is_empty() && text.len() <= TITLE_LIMIT && !text.chars().any(char::is_control) => {
            Ok(text.trim().to_owned())
        }
        Some(_) => Err(format!("{name} must be a view title of 1 to {TITLE_LIMIT} bytes")),
        None => Err(format!("This operation requires {name}: a view title as list reports it")),
    }
}

impl ViewsInput {
    fn validate(&self) -> Result<AgentViewsAction, String> {
        let given = [("view", self.view.is_some()), ("mode", self.mode.is_some()), ("with", self.with.is_some())];
        let takes: &[&str] = match self.operation {
            ViewsOperation::Open => &["view", "mode"],
            ViewsOperation::Close | ViewsOperation::Show => &["view"],
            ViewsOperation::Dock => &["view", "with"],
            ViewsOperation::List | ViewsOperation::ResetLayout => &[],
        };
        let extra: Vec<&str> =
            given.into_iter().filter(|(name, given)| *given && !takes.contains(name)).map(|(name, _)| name).collect();
        if !extra.is_empty() {
            let operation = serde_json::to_value(self.operation).ok();
            let operation = operation.as_ref().and_then(serde_json::Value::as_str).unwrap_or("this operation");
            return Err(format!("{operation} does not take {}", extra.join(", ")));
        }
        let view = || checked_title(&self.view, "view");
        Ok(match self.operation {
            ViewsOperation::List => AgentViewsAction::List,
            ViewsOperation::ResetLayout => AgentViewsAction::ResetLayout,
            ViewsOperation::Open => {
                let mode = self
                    .mode
                    .as_deref()
                    .map(|name| {
                        CorePresentation::from_name(name.trim())
                            .ok_or("mode must be selected, side-by-side or stacked")
                    })
                    .transpose()?;
                AgentViewsAction::Open { view: view()?, mode }
            }
            ViewsOperation::Close => AgentViewsAction::Close { view: view()? },
            ViewsOperation::Show => AgentViewsAction::Show { view: view()? },
            ViewsOperation::Dock => AgentViewsAction::Dock { view: view()?, with: checked_title(&self.with, "with")? },
        })
    }
}

fn words(action: &AgentViewsAction) -> Vec<String> {
    match action {
        AgentViewsAction::List => vec!["list".into()],
        AgentViewsAction::ResetLayout => vec!["reset_layout".into()],
        AgentViewsAction::Open { view, .. } => vec!["open".into(), view.clone()],
        AgentViewsAction::Close { view } => vec!["close".into(), view.clone()],
        AgentViewsAction::Show { view } => vec!["show".into(), view.clone()],
        AgentViewsAction::Dock { view, with } => vec!["dock".into(), view.clone(), with.clone()],
    }
}

/// The views the tool arranges: the project's debug workspace, or a fake in tests.
pub(crate) trait Views: Send + Sync + 'static {
    fn run(&self, action: AgentViewsAction, cx: &mut App) -> Result<String, String>;
}

struct ProjectViews(EntityId);

impl Views for ProjectViews {
    fn run(&self, action: AgentViewsAction, cx: &mut App) -> Result<String, String> {
        bkpt_host::agent_views(self.0, action, cx)
    }
}

pub(crate) struct ViewsTool {
    views: Box<dyn Views>,
}

impl ViewsTool {
    pub(crate) fn new(project: EntityId) -> Self {
        Self { views: Box::new(ProjectViews(project)) }
    }
}

impl AgentTool for ViewsTool {
    type Input = ViewsInput;
    type Output = String;
    const NAME: &'static str = "bkpt_views";
    fn kind() -> acp::ToolKind {
        acp::ToolKind::Other
    }
    fn allow_in_restricted_mode() -> bool {
        false
    }
    fn initial_title(&self, input: Result<Self::Input, serde_json::Value>, _: &mut App) -> SharedString {
        let view = |input: &ViewsInput| input.view.clone().unwrap_or_else(|| "a view".into());
        match input {
            Ok(input) => match input.operation {
                ViewsOperation::List => "List the debug views".into(),
                ViewsOperation::Open => format!("Open {}", view(&input)).into(),
                ViewsOperation::Close => format!("Close {}", view(&input)).into(),
                ViewsOperation::Show => format!("Show {}", view(&input)).into(),
                ViewsOperation::Dock => format!("Dock {}", view(&input)).into(),
                ViewsOperation::ResetLayout => "Reset the view layout".into(),
            },
            Err(_) => "Arrange the debug views".into(),
        }
    }
    fn run(
        self: Arc<Self>,
        input: ToolInput<Self::Input>,
        _: ToolCallEventStream,
        cx: &mut App,
    ) -> Task<Result<String, String>> {
        cx.spawn(async move |cx| {
            let input = input.recv().await.map_err(|error| error.to_string())?;
            let action = input.validate()?;
            // Views open and close as from the Views menu, without asking; a denial in settings still holds.
            let context = ToolPermissionContext::new(Self::NAME, words(&action));
            cx.update(|cx| crate::reject_writer_denial(&context, cx))?;
            cx.update(|cx| self.views.run(action, cx))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{Views, ViewsInput, ViewsOperation, ViewsTool};
    use agent::{AgentTool as _, ToolCallEventStream, ToolInput};
    use agent_settings::AgentSettings;
    use bkpt_host::{AgentViewsAction, CorePresentation};
    use gpui::{App, TestAppContext};
    use serde_json::json;
    use settings::Settings as _;
    use std::sync::{Arc, Mutex};

    fn input(operation: ViewsOperation) -> ViewsInput {
        ViewsInput { operation, view: None, mode: None, with: None }
    }

    fn named(operation: ViewsOperation, view: &str) -> ViewsInput {
        ViewsInput { view: Some(view.into()), ..input(operation) }
    }

    #[test]
    fn inputs_are_checked_before_anything_runs() {
        let cases: Vec<(ViewsInput, Result<AgentViewsAction, ()>)> = vec![
            (input(ViewsOperation::List), Ok(AgentViewsAction::List)),
            (input(ViewsOperation::ResetLayout), Ok(AgentViewsAction::ResetLayout)),
            (named(ViewsOperation::List, "Code"), Err(())),
            (named(ViewsOperation::Open, " ViewAlyzer Timeline "), Ok(AgentViewsAction::Open { view: "ViewAlyzer Timeline".into(), mode: None })),
            (ViewsInput { mode: Some("stacked".into()), ..named(ViewsOperation::Open, "Registers") }, Ok(AgentViewsAction::Open { view: "Registers".into(), mode: Some(CorePresentation::Stacked) })),
            (ViewsInput { mode: Some("tiled".into()), ..named(ViewsOperation::Open, "Registers") }, Err(())),
            (ViewsInput { mode: Some("stacked".into()), ..named(ViewsOperation::Show, "Registers") }, Err(())),
            (input(ViewsOperation::Open), Err(())),
            (named(ViewsOperation::Close, ""), Err(())),
            (named(ViewsOperation::Close, &"x".repeat(129)), Err(())),
            (named(ViewsOperation::Show, "Call\tStack"), Err(())),
            (named(ViewsOperation::Show, "Call Stack"), Ok(AgentViewsAction::Show { view: "Call Stack".into() })),
            (ViewsInput { with: Some("Code".into()), ..named(ViewsOperation::Dock, "Registers") }, Ok(AgentViewsAction::Dock { view: "Registers".into(), with: "Code".into() })),
            (named(ViewsOperation::Dock, "Registers"), Err(())),
            (ViewsInput { with: Some("Code".into()), ..named(ViewsOperation::Close, "Registers") }, Err(())),
        ];
        for (index, (given, expected)) in cases.into_iter().enumerate() {
            assert_eq!(given.validate().map_err(|_| ()), expected, "case {index}");
        }
        assert!(serde_json::from_value::<ViewsInput>(json!({"operation": "split"})).is_err());
        assert!(serde_json::from_value::<ViewsInput>(json!({"operation": "open", "view": "Code", "edge": "left"})).is_err());
        assert!(serde_json::from_value::<ViewsInput>(json!({"operation": "reset_layout"})).is_ok());
    }

    #[derive(Default)]
    struct FakeViews {
        calls: Mutex<Vec<AgentViewsAction>>,
    }

    impl Views for Arc<FakeViews> {
        fn run(&self, action: AgentViewsAction, _: &mut App) -> Result<String, String> {
            self.calls.lock().map_err(|error| error.to_string())?.push(action.clone());
            Ok(format!("did {action:?}"))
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

    #[gpui::test]
    async fn views_change_without_asking_unless_settings_deny_the_tool(cx: &mut TestAppContext) {
        init(settings::ToolPermissionMode::Confirm, cx);
        let views = Arc::new(FakeViews::default());
        let tool = Arc::new(ViewsTool { views: Box::new(views.clone()) });
        let (stream, _events) = ToolCallEventStream::test();
        let given = ViewsInput { with: Some("Code".into()), ..named(ViewsOperation::Dock, "Registers") };
        let docked = cx.update(|cx| tool.clone().run(ToolInput::resolved(given), stream, cx)).await;
        assert_eq!(docked, Ok("did Dock { view: \"Registers\", with: \"Code\" }".into()));

        init(settings::ToolPermissionMode::Deny, cx);
        let (stream, _events) = ToolCallEventStream::test();
        let refused = cx.update(|cx| tool.clone().run(ToolInput::resolved(input(ViewsOperation::List)), stream, cx)).await;
        assert!(refused.is_err());
        assert_eq!(views.calls.lock().map(|calls| calls.len()).unwrap_or_default(), 1);
    }
}
