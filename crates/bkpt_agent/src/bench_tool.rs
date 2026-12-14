// SPDX-License-Identifier: GPL-3.0-or-later
//! The bench instruments of Studio's Instruments panel, for Zed's own agent
//! loop. Reads, watches and releases go through the project's bench owner,
//! the same as the panel's controls.
use agent::{AgentTool, ToolCallEventStream, ToolInput, ToolPermissionContext};
use agent_client_protocol::v2::schema as acp;
use bkpt_host::{AgentBenchAction, ChartType, RecordingConsent, RecordingQuestion, StatedPlace};
use futures::FutureExt as _;
use gpui::{App, EntityId, SharedString, Task};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

const ID_LIMIT: usize = 256;
const PAGE_LIMIT: usize = 16;
const DEFAULT_PAGE: usize = 8;
const OFFSET_LIMIT: usize = 10_000;

/// Read and drive the bench instruments shown in Studio's Instruments panel.
/// Call status first: it lists each instrument with its state, channels and
/// quantities, the test point each channel is on, the running watches and who
/// started them, the newest values and the last readings. discover finds the
/// connected instruments. measure takes one reading of instrument, channel
/// and quantity as status or discover reports them. watch_start reads one
/// quantity repeatedly into Traces; watch_stop and release stop watches this
/// conversation started, never the engineer's. watch_start's optional chart
/// and the chart action choose how Traces draws a reading's series, by the
/// names of the chart type menu on its tile: graph, bar, scatter, impulse,
/// enum, rtos, level, toggle, counter, gauge, angle, histogram, table or
/// register. A steady value such as Vpp reads best as a counter, a changing
/// one as a graph. chart changes the series Traces holds already for the
/// channel's current test point and can set window_seconds, the Traces time
/// window (1, 5, 10, 30 or 60); the engineer can change both afterwards.
/// status reports a page of the series with their charts, paged with the
/// instruments by next_offset, and the window. A reading belongs to a physical
/// site only as far as the channel's test point says. test_point_add and
/// assign record a test point and the channel on it only from an explicit
/// statement by the engineer about where a lead is, quoted in
/// engineer_statement; the engineer confirms each unless their tool permission
/// settings allow this tool without asking, and then the record says it is
/// saved, not confirmed. Never infer a hookup from
/// a schematic or a signal name. This tool cannot move, rename or remove test
/// points or take a channel off one. Read the bkpt-system-graph skill for what
/// a test point establishes.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BenchInput {
    pub action: BenchAction,
    /// Required by measure, watch_start, watch_stop, chart, release and assign: an instrument id from status.
    pub instrument: Option<String>,
    /// Required by measure, watch_start, watch_stop, chart and assign: a channel id from status.
    pub channel: Option<String>,
    /// Required by measure, watch_start, watch_stop and chart: a quantity id the channel offers.
    pub quantity: Option<String>,
    /// watch_start and chart: the chart type Traces draws the series with, a name from its tile's type menu in lower case, such as counter or graph.
    pub chart: Option<String>,
    /// chart only: the Traces time window in seconds, one of 1, 5, 10, 30 or 60.
    pub window_seconds: Option<u64>,
    /// test_point_add on a place of the open System Graph: the instance id bkpt_system reports. Give contact with it.
    pub instance: Option<String>,
    /// test_point_add on a place of the open System Graph: a contact id of that instance (a pin, pad or net) as bkpt_system reports it.
    pub contact: Option<String>,
    /// test_point_add for a point the graph does not hold: the label the engineer gave it, up to 128 bytes. Give it instead of instance and contact.
    pub label: Option<String>,
    /// Required by assign: the test point id from status that the channel's tip is on.
    pub test_point: Option<String>,
    /// assign only, optional: the test point id from status that the channel's reference lead clips to.
    pub reference: Option<String>,
    /// Required by test_point_add and assign: the engineer's own words that state where the lead is, quoted exactly, 1 to 500 bytes.
    pub engineer_statement: Option<String>,
    /// status only: the first instrument of the page, from next_offset.
    pub offset: Option<usize>,
    /// status only: instruments per page, 1 to 16 (default 8).
    pub limit: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BenchAction {
    Status,
    Discover,
    Measure,
    WatchStart,
    WatchStop,
    Chart,
    Release,
    TestPointAdd,
    Assign,
}

/// What a validated input asks for.
#[derive(Clone, Debug, PartialEq)]
enum Asked {
    Status { offset: usize, limit: usize },
    Discover,
    Measure(Reading),
    WatchStart(Reading, Option<ChartType>),
    WatchStop(Reading),
    Chart { reading: Reading, chart: Option<ChartType>, window_seconds: Option<i64> },
    Release(String),
    TestPointAdd { place: StatedPlace, statement: String },
    Assign(Hookup),
}

/// A channel's leads as the engineer stated them.
#[derive(Clone, Debug, PartialEq)]
struct Hookup {
    instrument: String,
    channel: String,
    test_point: String,
    reference: Option<String>,
    statement: String,
}

/// One quantity of one channel of one instrument, as status reports them.
#[derive(Clone, Debug, PartialEq)]
struct Reading {
    instrument: String,
    channel: String,
    quantity: String,
}

fn checked_id(value: &Option<String>, name: &str) -> Result<String, String> {
    match value {
        Some(text) if !text.trim().is_empty() && text.len() <= ID_LIMIT && !text.chars().any(char::is_control) => {
            Ok(text.clone())
        }
        Some(_) => Err(format!("{name} must be 1 to {ID_LIMIT} bytes of plain text")),
        None => Err(format!("This action requires {name}")),
    }
}

/// The engineer's words, kept as given: they are quoted to the engineer and
/// saved with what they state.
fn checked_statement(value: &Option<String>) -> Result<String, String> {
    match value {
        Some(text) => bkpt_host::check_statement(text).map(|()| text.clone()),
        None => Err(
            "This action requires engineer_statement: the engineer's own words that say where the lead is".into(),
        ),
    }
}

impl BenchInput {
    /// The fields given that `action` does not take, by name.
    fn unexpected(&self, takes: &[&str]) -> Result<(), String> {
        let given = [
            ("instrument", self.instrument.is_some()),
            ("channel", self.channel.is_some()),
            ("quantity", self.quantity.is_some()),
            ("chart", self.chart.is_some()),
            ("window_seconds", self.window_seconds.is_some()),
            ("instance", self.instance.is_some()),
            ("contact", self.contact.is_some()),
            ("label", self.label.is_some()),
            ("test_point", self.test_point.is_some()),
            ("reference", self.reference.is_some()),
            ("engineer_statement", self.engineer_statement.is_some()),
        ];
        let extra: Vec<&str> = given
            .into_iter()
            .filter(|(name, given)| *given && !takes.contains(name))
            .map(|(name, _)| name)
            .collect();
        if extra.is_empty() {
            Ok(())
        } else {
            let action = serde_json::to_value(self.action).ok();
            let action = action.as_ref().and_then(Value::as_str).unwrap_or("this action");
            Err(format!("{action} does not take {}", extra.join(", ")))
        }
    }

    fn validate(&self) -> Result<Asked, String> {
        let paging = self.offset.is_some() || self.limit.is_some();
        if paging && self.action != BenchAction::Status {
            return Err("Only status accepts offset and limit".into());
        }
        let reading_taking = |takes: &[&str]| -> Result<Reading, String> {
            self.unexpected(takes)?;
            Ok(Reading {
                instrument: checked_id(&self.instrument, "instrument")?,
                channel: checked_id(&self.channel, "channel")?,
                quantity: checked_id(&self.quantity, "quantity")?,
            })
        };
        let reading = || reading_taking(&["instrument", "channel", "quantity"]);
        let chart = || self.chart.as_deref().map(bkpt_host::chart_type).transpose();
        match self.action {
            BenchAction::Status => {
                self.unexpected(&[])?;
                let limit = self.limit.unwrap_or(DEFAULT_PAGE);
                let offset = self.offset.unwrap_or(0);
                if !(1..=PAGE_LIMIT).contains(&limit) || offset > OFFSET_LIMIT {
                    return Err(format!("limit must be 1 to {PAGE_LIMIT} and offset at most {OFFSET_LIMIT}"));
                }
                Ok(Asked::Status { offset, limit })
            }
            BenchAction::Discover => {
                self.unexpected(&[])?;
                Ok(Asked::Discover)
            }
            BenchAction::Measure => reading().map(Asked::Measure),
            BenchAction::WatchStart => {
                let reading = reading_taking(&["instrument", "channel", "quantity", "chart"])?;
                Ok(Asked::WatchStart(reading, chart()?))
            }
            BenchAction::WatchStop => reading().map(Asked::WatchStop),
            BenchAction::Chart => {
                let reading = reading_taking(&["instrument", "channel", "quantity", "chart", "window_seconds"])?;
                if self.chart.is_none() && self.window_seconds.is_none() {
                    return Err("chart takes chart, window_seconds or both".into());
                }
                Ok(Asked::Chart {
                    reading,
                    chart: chart()?,
                    window_seconds: self.window_seconds.map(bkpt_host::trace_window).transpose()?,
                })
            }
            BenchAction::Release => {
                if self.channel.is_some() || self.quantity.is_some() {
                    return Err("release accepts only instrument".into());
                }
                self.unexpected(&["instrument"])?;
                checked_id(&self.instrument, "instrument").map(Asked::Release)
            }
            BenchAction::TestPointAdd => {
                self.unexpected(&["instance", "contact", "label", "engineer_statement"])?;
                let place = match (&self.instance, &self.contact, &self.label) {
                    (Some(_), Some(_), None) => StatedPlace::Graph {
                        instance: checked_id(&self.instance, "instance")?,
                        contact: checked_id(&self.contact, "contact")?,
                    },
                    (None, None, Some(label)) => {
                        bkpt_host::check_label(label)?;
                        StatedPlace::Label(label.trim().to_owned())
                    }
                    _ => {
                        return Err(
                            "test_point_add takes either instance and contact of the open System Graph, or a label for a point the graph does not hold".into(),
                        );
                    }
                };
                Ok(Asked::TestPointAdd { place, statement: checked_statement(&self.engineer_statement)? })
            }
            BenchAction::Assign => {
                self.unexpected(&["instrument", "channel", "test_point", "reference", "engineer_statement"])?;
                Ok(Asked::Assign(Hookup {
                    instrument: checked_id(&self.instrument, "instrument")?,
                    channel: checked_id(&self.channel, "channel")?,
                    test_point: checked_id(&self.test_point, "test_point")?,
                    reference: self
                        .reference
                        .as_ref()
                        .map(|_| checked_id(&self.reference, "reference"))
                        .transpose()?,
                    statement: checked_statement(&self.engineer_statement)?,
                }))
            }
        }
    }
}

impl Asked {
    /// Starting, stopping and releasing watches hold or free an instrument,
    /// so they go through the engineer's permission settings.
    fn executes(&self) -> bool {
        matches!(self, Self::WatchStart(..) | Self::WatchStop(..) | Self::Release(_))
    }

    /// Recording a hookup the engineer stated is asked each time, with the
    /// question the project's graph and bench describe it in.
    fn records(&self) -> bool {
        matches!(self, Self::TestPointAdd { .. } | Self::Assign(_))
    }

    fn words(&self) -> Vec<String> {
        let reading = |verb: &str, reading: &Reading| {
            vec![verb.into(), reading.instrument.clone(), reading.channel.clone(), reading.quantity.clone()]
        };
        match self {
            Self::Status { .. } => vec!["status".into()],
            Self::Discover => vec!["discover".into()],
            Self::Measure(asked) => reading("measure", asked),
            Self::WatchStart(asked, _) => reading("watch_start", asked),
            Self::WatchStop(asked) => reading("watch_stop", asked),
            Self::Chart { reading: asked, .. } => reading("chart", asked),
            Self::Release(instrument) => vec!["release".into(), instrument.clone()],
            Self::TestPointAdd { place: StatedPlace::Graph { instance, contact }, .. } => {
                vec!["test_point_add".into(), instance.clone(), contact.clone()]
            }
            Self::TestPointAdd { place: StatedPlace::Label(label), .. } => vec!["test_point_add".into(), label.clone()],
            Self::Assign(hookup) => {
                let mut words =
                    vec!["assign".into(), hookup.instrument.clone(), hookup.channel.clone(), hookup.test_point.clone()];
                words.extend(hookup.reference.clone());
                words
            }
        }
    }

    /// What the engineer is asked before a watch starts or stops.
    fn question(&self) -> Option<String> {
        match self {
            Self::WatchStart(Reading { instrument, channel, quantity }, _) => Some(format!(
                "Watch {quantity} on {channel} of {instrument} into Traces? This holds the instrument until the watch stops."
            )),
            Self::WatchStop(Reading { instrument, channel, quantity }) => {
                Some(format!("Stop watching {quantity} on {channel} of {instrument}?"))
            }
            Self::Release(instrument) => Some(format!("Stop this conversation's watches on {instrument} and let it go?")),
            Self::Status { .. }
            | Self::Discover
            | Self::Measure(..)
            | Self::Chart { .. }
            | Self::TestPointAdd { .. }
            | Self::Assign(_) => None,
        }
    }

    /// The bench action, with what let a recording happen.
    fn into_action(self, consent: RecordingConsent) -> Option<AgentBenchAction> {
        let parts = |reading: Reading| (reading.instrument, reading.channel, reading.quantity);
        Some(match self {
            Self::Status { .. } => return None,
            Self::Discover => AgentBenchAction::Discover,
            Self::Measure(reading) => {
                let (instrument, channel, quantity) = parts(reading);
                AgentBenchAction::Measure { instrument, channel, quantity }
            }
            Self::WatchStart(reading, chart) => {
                let (instrument, channel, quantity) = parts(reading);
                AgentBenchAction::WatchStart { instrument, channel, quantity, chart }
            }
            Self::WatchStop(reading) => {
                let (instrument, channel, quantity) = parts(reading);
                AgentBenchAction::WatchStop { instrument, channel, quantity }
            }
            Self::Chart { reading, chart, window_seconds } => {
                let (instrument, channel, quantity) = parts(reading);
                AgentBenchAction::Chart { instrument, channel, quantity, chart, window_seconds }
            }
            Self::Release(instrument) => AgentBenchAction::Release { instrument },
            Self::TestPointAdd { place, statement } => AgentBenchAction::TestPointAdd { place, statement, consent },
            Self::Assign(Hookup { instrument, channel, test_point, reference, statement }) => {
                AgentBenchAction::Assign { instrument, channel, test_point, reference, statement, consent }
            }
        })
    }
}

/// The bench the tool drives: Studio's bench owner for the project, or a
/// fake in tests.
pub(crate) trait Bench: Send + Sync + 'static {
    fn status(&self, conversation: &str, offset: usize, limit: usize, cx: &mut App) -> Result<Value, String>;
    /// What the engineer is asked before `action` records a hookup, if
    /// anything, with the document it was checked in; `None` when the
    /// action records nothing.
    fn question(&self, action: &AgentBenchAction, cx: &mut App) -> Result<Option<RecordingQuestion>, String>;
    fn run(
        &self,
        conversation: &str,
        action: AgentBenchAction,
        cancelled: Arc<AtomicBool>,
        cx: &mut App,
    ) -> Result<Task<Result<String, String>>, String>;
}

/// The project's bench owner, the one the Instruments panel shows.
struct ProjectBench(EntityId);

impl Bench for ProjectBench {
    fn status(&self, conversation: &str, offset: usize, limit: usize, cx: &mut App) -> Result<Value, String> {
        bkpt_host::agent_bench_status(self.0, conversation, offset, limit, cx)
    }

    fn question(&self, action: &AgentBenchAction, cx: &mut App) -> Result<Option<RecordingQuestion>, String> {
        bkpt_host::agent_bench_question(self.0, action, cx)
    }

    fn run(
        &self,
        conversation: &str,
        action: AgentBenchAction,
        cancelled: Arc<AtomicBool>,
        cx: &mut App,
    ) -> Result<Task<Result<String, String>>, String> {
        bkpt_host::agent_bench(self.0, conversation, action, cancelled, cx)
    }
}

pub(crate) struct BenchTool {
    bench: Box<dyn Bench>,
    conversation: String,
}

impl BenchTool {
    pub(crate) fn new(project: EntityId, conversation: String) -> Self {
        Self { bench: Box::new(ProjectBench(project)), conversation }
    }
}

/// Interrupts the bench request when the agent turn that asked goes away.
struct CancelOnDrop(Arc<AtomicBool>);
impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

impl AgentTool for BenchTool {
    type Input = BenchInput;
    type Output = String;
    const NAME: &'static str = "bkpt_bench";
    fn kind() -> acp::ToolKind {
        acp::ToolKind::Execute
    }
    fn allow_in_restricted_mode() -> bool {
        false
    }
    fn initial_title(&self, input: Result<Self::Input, serde_json::Value>, _: &mut App) -> SharedString {
        match input.map(|input| input.action) {
            Ok(BenchAction::Status) => "Read the bench".into(),
            Ok(BenchAction::Discover) => "Discover bench instruments".into(),
            Ok(BenchAction::Measure) => "Measure on the bench".into(),
            Ok(BenchAction::WatchStart) => "Watch a bench reading".into(),
            Ok(BenchAction::WatchStop) => "Stop a bench watch".into(),
            Ok(BenchAction::Chart) => "Set how Traces draws a bench reading".into(),
            Ok(BenchAction::Release) => "Release a bench instrument".into(),
            Ok(BenchAction::TestPointAdd) => "Record a test point the engineer stated".into(),
            Ok(BenchAction::Assign) => "Record a channel hookup the engineer stated".into(),
            Err(_) => "Use the bench instruments".into(),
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
            let asked = input.validate()?;
            // A tool the engineer denied in settings stays denied for reads too.
            let context = ToolPermissionContext::new(Self::NAME, asked.words());
            cx.update(|cx| crate::reject_writer_denial(&context, cx))?;
            let (question, shown) = if asked.records() {
                let Some(action) = asked.clone().into_action(RecordingConsent::default()) else {
                    return Err("Nothing to do".into());
                };
                match cx.update(|cx| self.bench.question(&action, cx))? {
                    Some(RecordingQuestion { text, shown }) => (text, shown),
                    None => (None, Default::default()),
                }
            } else if asked.executes() {
                (asked.question(), Default::default())
            } else {
                (None, Default::default())
            };
            let mut engineer_answered = false;
            if let Some(question) = question.filter(|_| cx.update(|cx| crate::asks_first(&context, cx))) {
                // Holding an instrument or recording a hookup is asked each
                // time, as the other BKPT tools that act ask, unless the
                // engineer's settings allow this tool without asking.
                let decision = cx.update(|cx| {
                    event_stream.prompt_for_decision(Some(question), None, crate::writer_choices(), cx)
                });
                let decision = futures::select! {
                    decision = decision.fuse() => decision.map_err(|error| error.to_string())?,
                    _ = event_stream.cancelled_by_user().fuse() => {
                        return Err("The turn was stopped before the engineer answered".into());
                    }
                };
                if decision.0.as_ref() != "allow" {
                    return Err("The engineer declined this bench action".into());
                }
                cx.update(|cx| crate::reject_writer_denial(&context, cx))?;
                engineer_answered = true;
            }
            if let Asked::Status { offset, limit } = asked {
                return cx
                    .update(|cx| self.bench.status(&self.conversation, offset, limit, cx))
                    .map(|value| value.to_string());
            }
            let Some(action) = asked.into_action(RecordingConsent { shown, engineer_answered }) else {
                return Err("Nothing to do".into());
            };
            let cancelled = Arc::new(AtomicBool::new(false));
            let stop_with_turn = CancelOnDrop(cancelled.clone());
            let mut work = cx
                .update(|cx| self.bench.run(&self.conversation, action, cancelled.clone(), cx))?
                .fuse();
            futures::select! {
                result = work => result,
                _ = event_stream.cancelled_by_user().fuse() => {
                    drop(stop_with_turn);
                    work.await
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{Asked, Bench, BenchAction, BenchInput, BenchTool, ChartType, Hookup, Reading};
    use agent::{AgentTool as _, ToolCallEventStream, ToolInput};
    use agent_client_protocol::v2::schema as acp;
    use agent_settings::AgentSettings;
    use bkpt_host::{AgentBenchAction, RecordingQuestion, StatedPlace};
    use futures::channel::oneshot;
    use gpui::{App, Task, TestAppContext};
    use serde_json::{Value, json};
    use settings::Settings as _;
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    };

    fn input(action: BenchAction) -> BenchInput {
        BenchInput {
            action,
            instrument: None,
            channel: None,
            quantity: None,
            chart: None,
            window_seconds: None,
            instance: None,
            contact: None,
            label: None,
            test_point: None,
            reference: None,
            engineer_statement: None,
            offset: None,
            limit: None,
        }
    }

    const STATED: &str = "oscilloscope channel 1 probe on PD11";

    fn graph_point() -> BenchInput {
        BenchInput {
            instance: Some("root/Controller/U3".into()),
            contact: Some("PD11".into()),
            engineer_statement: Some(STATED.into()),
            ..input(BenchAction::TestPointAdd)
        }
    }

    fn hookup() -> BenchInput {
        BenchInput {
            instrument: Some("scope/Siglent/SDS3034X HD/S1".into()),
            channel: Some("CH1".into()),
            test_point: Some("tp-0000abcd".into()),
            engineer_statement: Some(STATED.into()),
            ..input(BenchAction::Assign)
        }
    }

    fn asked_hookup(reference: Option<&str>) -> Asked {
        Asked::Assign(Hookup {
            instrument: "scope/Siglent/SDS3034X HD/S1".into(),
            channel: "CH1".into(),
            test_point: "tp-0000abcd".into(),
            reference: reference.map(str::to_owned),
            statement: STATED.into(),
        })
    }

    fn reading(action: BenchAction) -> BenchInput {
        BenchInput {
            instrument: Some("scope/Siglent/SDS/1".into()),
            channel: Some("CH1".into()),
            quantity: Some("vpp".into()),
            ..input(action)
        }
    }

    fn asked_reading() -> Reading {
        Reading { instrument: "scope/Siglent/SDS/1".into(), channel: "CH1".into(), quantity: "vpp".into() }
    }

    #[test]
    fn inputs_are_checked_before_anything_runs() {
        let long = "x".repeat(257);
        let cases: Vec<(BenchInput, Result<Asked, ()>)> = vec![
            (input(BenchAction::Status), Ok(Asked::Status { offset: 0, limit: 8 })),
            (BenchInput { offset: Some(8), limit: Some(16), ..input(BenchAction::Status) }, Ok(Asked::Status { offset: 8, limit: 16 })),
            (BenchInput { limit: Some(0), ..input(BenchAction::Status) }, Err(())),
            (BenchInput { limit: Some(17), ..input(BenchAction::Status) }, Err(())),
            (BenchInput { offset: Some(10_001), ..input(BenchAction::Status) }, Err(())),
            (BenchInput { instrument: Some("scope".into()), ..input(BenchAction::Status) }, Err(())),
            (input(BenchAction::Discover), Ok(Asked::Discover)),
            (BenchInput { limit: Some(4), ..input(BenchAction::Discover) }, Err(())),
            (BenchInput { channel: Some("CH1".into()), ..input(BenchAction::Discover) }, Err(())),
            (reading(BenchAction::Measure), Ok(Asked::Measure(asked_reading()))),
            (BenchInput { quantity: None, ..reading(BenchAction::Measure) }, Err(())),
            (BenchInput { quantity: Some(" ".into()), ..reading(BenchAction::WatchStart) }, Err(())),
            (BenchInput { channel: Some(long), ..reading(BenchAction::WatchStart) }, Err(())),
            (BenchInput { channel: Some("CH\n1".into()), ..reading(BenchAction::WatchStop) }, Err(())),
            (reading(BenchAction::WatchStop), Ok(Asked::WatchStop(asked_reading()))),
            (BenchInput { instrument: Some("psu/Siglent/SPD/2".into()), ..input(BenchAction::Release) }, Ok(Asked::Release("psu/Siglent/SPD/2".into()))),
            (reading(BenchAction::Release), Err(())),
            (input(BenchAction::Release), Err(())),
        ];
        for (index, (given, expected)) in cases.into_iter().enumerate() {
            assert_eq!(given.validate().map_err(|_| ()), expected, "case {index}");
        }
        assert!(serde_json::from_value::<BenchInput>(json!({"action": "status", "lead": "TP1"})).is_err());
        assert!(serde_json::from_value::<BenchInput>(json!({"action": "unassign"})).is_err());
        assert!(serde_json::from_value::<BenchInput>(json!({"action": "test_point_remove"})).is_err());
        // The recording fields parse for every action and are refused by
        // validation where the action does not take them.
        let refused = |value: Value| serde_json::from_value::<BenchInput>(value).map(|input| input.validate().is_err());
        assert_eq!(refused(json!({"action": "status", "test_point": "TP1"})).ok(), Some(true));
        assert_eq!(refused(json!({"action": "assign"})).ok(), Some(true));
    }

    #[test]
    fn chart_types_and_windows_are_checked_before_anything_runs() {
        let chart = |name: &str| Some(name.to_owned());
        let charted = |chart, window_seconds| Asked::Chart { reading: asked_reading(), chart, window_seconds };
        let cases: Vec<(BenchInput, Result<Asked, ()>)> = vec![
            (BenchInput { chart: chart("counter"), ..reading(BenchAction::WatchStart) }, Ok(Asked::WatchStart(asked_reading(), Some(ChartType::Counter)))),
            (BenchInput { chart: chart("Gauge"), ..reading(BenchAction::WatchStart) }, Ok(Asked::WatchStart(asked_reading(), Some(ChartType::Gauge)))),
            (reading(BenchAction::WatchStart), Ok(Asked::WatchStart(asked_reading(), None))),
            (BenchInput { chart: chart("pie"), ..reading(BenchAction::WatchStart) }, Err(())),
            (BenchInput { window_seconds: Some(5), ..reading(BenchAction::WatchStart) }, Err(())),
            (BenchInput { chart: chart("graph"), ..reading(BenchAction::Measure) }, Err(())),
            (BenchInput { chart: chart("graph"), ..reading(BenchAction::WatchStop) }, Err(())),
            (BenchInput { chart: chart("counter"), ..reading(BenchAction::Chart) }, Ok(charted(Some(ChartType::Counter), None))),
            (BenchInput { chart: chart("rtos"), window_seconds: Some(60), ..reading(BenchAction::Chart) }, Ok(charted(Some(ChartType::Rtos), Some(60)))),
            (BenchInput { window_seconds: Some(5), ..reading(BenchAction::Chart) }, Ok(charted(None, Some(5)))),
            (reading(BenchAction::Chart), Err(())),
            (BenchInput { window_seconds: Some(2), ..reading(BenchAction::Chart) }, Err(())),
            (BenchInput { window_seconds: Some(0), ..reading(BenchAction::Chart) }, Err(())),
            (BenchInput { window_seconds: Some(u64::MAX), ..reading(BenchAction::Chart) }, Err(())),
            (BenchInput { chart: chart(""), ..reading(BenchAction::Chart) }, Err(())),
            (BenchInput { chart: chart("counter"), quantity: None, ..reading(BenchAction::Chart) }, Err(())),
            (BenchInput { chart: chart("counter"), test_point: Some("tp-1".into()), ..reading(BenchAction::Chart) }, Err(())),
            (BenchInput { chart: chart("counter"), limit: Some(4), ..reading(BenchAction::Chart) }, Err(())),
        ];
        for (index, (given, expected)) in cases.into_iter().enumerate() {
            assert_eq!(given.validate().map_err(|_| ()), expected, "case {index}");
        }
        // Every name the tile's type menu shows is accepted, in lower case.
        for kind in ChartType::ALL {
            let given = BenchInput { chart: Some(kind.name()), ..reading(BenchAction::Chart) };
            assert_eq!(given.validate(), Ok(charted(Some(kind), None)));
        }
        let refused = BenchInput { chart: chart("pie"), ..reading(BenchAction::Chart) }.validate();
        assert!(refused.is_err_and(|message| message.contains("counter") && message.contains("graph")));
        let refused = BenchInput { window_seconds: Some(2), ..reading(BenchAction::Chart) }.validate();
        assert_eq!(refused, Err("window_seconds must be one of 1, 5, 10, 30, 60, the Traces view's windows".into()));
        assert_eq!(charted(Some(ChartType::Counter), None).words(), ["chart", "scope/Siglent/SDS/1", "CH1", "vpp"]);
    }

    #[gpui::test]
    async fn a_chart_change_needs_no_prompt_but_a_denial_holds(cx: &mut TestAppContext) {
        init(settings::ToolPermissionMode::Confirm, cx);
        let bench = Arc::new(FakeBench::default());
        let given = BenchInput { chart: Some("counter".into()), window_seconds: Some(5), ..reading(BenchAction::Chart) };
        let (stream, _events) = ToolCallEventStream::test();
        let changed = cx.update(|cx| tool(&bench).run(ToolInput::resolved(given.clone()), stream, cx)).await;
        assert!(changed.expect("presentation only, nothing to ask").contains("chart scope/Siglent/SDS/1 CH1 vpp counter 5"));
        let started = BenchInput { chart: Some("counter".into()), ..reading(BenchAction::WatchStart) };
        let (stream, mut events) = ToolCallEventStream::test();
        let running = cx.update(|cx| tool(&bench).run(ToolInput::resolved(started), stream, cx));
        events.expect_authorization().await.response.send(answer("allow")).ok();
        assert!(running.await.expect("approved").contains("watch_start scope/Siglent/SDS/1 CH1 vpp counter"));

        init(settings::ToolPermissionMode::Deny, cx);
        let before = calls(&bench).len();
        let (stream, _events) = ToolCallEventStream::test();
        let refused = cx.update(|cx| tool(&bench).run(ToolInput::resolved(given), stream, cx)).await;
        assert!(refused.is_err());
        assert_eq!(calls(&bench).len(), before);
    }

    #[test]
    fn recording_inputs_need_the_engineers_words_and_one_place() {
        let graph = Asked::TestPointAdd {
            place: StatedPlace::Graph { instance: "root/Controller/U3".into(), contact: "PD11".into() },
            statement: STATED.into(),
        };
        let label = Asked::TestPointAdd { place: StatedPlace::Label("SOUNDER_DRV at PD11".into()), statement: STATED.into() };
        let labelled = BenchInput { instance: None, contact: None, label: Some(" SOUNDER_DRV at PD11 ".into()), ..graph_point() };
        let cases: Vec<(BenchInput, Result<Asked, ()>)> = vec![
            (graph_point(), Ok(graph)),
            (labelled.clone(), Ok(label)),
            (BenchInput { engineer_statement: Some("x".repeat(500)), ..graph_point() }, Ok(Asked::TestPointAdd {
                place: StatedPlace::Graph { instance: "root/Controller/U3".into(), contact: "PD11".into() },
                statement: "x".repeat(500),
            })),
            (BenchInput { engineer_statement: Some("line one\nline two".into()), ..labelled.clone() }, Ok(Asked::TestPointAdd {
                place: StatedPlace::Label("SOUNDER_DRV at PD11".into()),
                statement: "line one\nline two".into(),
            })),
            (BenchInput { engineer_statement: None, ..graph_point() }, Err(())),
            (BenchInput { engineer_statement: Some("  ".into()), ..graph_point() }, Err(())),
            (BenchInput { engineer_statement: Some("x".repeat(501)), ..graph_point() }, Err(())),
            (BenchInput { engineer_statement: Some("probe\u{0}on PD11".into()), ..graph_point() }, Err(())),
            (BenchInput { contact: None, ..graph_point() }, Err(())),
            (BenchInput { instance: None, ..graph_point() }, Err(())),
            (BenchInput { label: Some("TP1".into()), ..graph_point() }, Err(())),
            (BenchInput { instance: None, contact: None, ..graph_point() }, Err(())),
            (BenchInput { label: Some("x".repeat(129)), ..labelled.clone() }, Err(())),
            (BenchInput { label: Some("TP\t1".into()), ..labelled.clone() }, Err(())),
            (BenchInput { instrument: Some("scope".into()), ..graph_point() }, Err(())),
            (BenchInput { test_point: Some("tp-1".into()), ..labelled.clone() }, Err(())),
            (hookup(), Ok(asked_hookup(None))),
            (BenchInput { reference: Some("tp-0000ef01".into()), ..hookup() }, Ok(asked_hookup(Some("tp-0000ef01")))),
            (BenchInput { engineer_statement: None, ..hookup() }, Err(())),
            (BenchInput { test_point: None, ..hookup() }, Err(())),
            (BenchInput { channel: None, ..hookup() }, Err(())),
            (BenchInput { instrument: Some(" ".into()), ..hookup() }, Err(())),
            (BenchInput { reference: Some(String::new()), ..hookup() }, Err(())),
            (BenchInput { quantity: Some("vpp".into()), ..hookup() }, Err(())),
            (BenchInput { label: Some("TP1".into()), ..hookup() }, Err(())),
            (BenchInput { limit: Some(4), ..hookup() }, Err(())),
            (BenchInput { engineer_statement: Some(STATED.into()), ..reading(BenchAction::Measure) }, Err(())),
            (BenchInput { test_point: Some("tp-1".into()), ..reading(BenchAction::WatchStart) }, Err(())),
            (BenchInput { reference: Some("tp-1".into()), instrument: Some("scope".into()), ..input(BenchAction::Release) }, Err(())),
        ];
        for (index, (given, expected)) in cases.into_iter().enumerate() {
            assert_eq!(given.validate().map_err(|_| ()), expected, "case {index}");
        }
    }

    #[test]
    fn only_watches_and_releases_ask_for_permission() {
        assert!(!Asked::Status { offset: 0, limit: 8 }.executes());
        assert!(!Asked::Discover.executes());
        assert!(!Asked::Measure(asked_reading()).executes());
        assert!(Asked::WatchStart(asked_reading(), None).executes());
        assert!(!Asked::Chart { reading: asked_reading(), chart: Some(ChartType::Counter), window_seconds: None }.executes());
        assert!(Asked::WatchStop(asked_reading()).executes());
        assert!(Asked::Release("scope".into()).executes());
        assert!(!asked_hookup(None).executes() && asked_hookup(None).records());
        assert!(!Asked::Measure(asked_reading()).records());
    }

    #[test]
    fn a_rule_can_match_an_assignments_reference_point() {
        assert_eq!(
            asked_hookup(Some("tp-0000ef01")).words(),
            ["assign", "scope/Siglent/SDS3034X HD/S1", "CH1", "tp-0000abcd", "tp-0000ef01"]
        );
        assert_eq!(asked_hookup(None).words().len(), 4);
    }

    /// A bench that records what reaches it and answers each action with
    /// what it was asked, or holds a measurement until it is cancelled.
    #[derive(Default)]
    struct FakeBench {
        calls: Mutex<Vec<String>>,
        hold_measure: AtomicBool,
        held: Mutex<Option<(Arc<AtomicBool>, oneshot::Sender<Result<String, String>>)>>,
        /// What a recording asks for is recorded already: nothing to ask.
        already_recorded: AtomicBool,
        /// Whether an engineer answered each recording that reached the bench.
        answered: Mutex<Vec<bool>>,
    }

    impl Bench for Arc<FakeBench> {
        fn status(&self, conversation: &str, offset: usize, limit: usize, _: &mut App) -> Result<Value, String> {
            self.calls.lock().map_err(|error| error.to_string())?.push(format!("status {offset} {limit}"));
            Ok(json!({"conversation": conversation, "offset": offset}))
        }

        fn question(&self, action: &AgentBenchAction, _: &mut App) -> Result<Option<RecordingQuestion>, String> {
            let (subject, statement) = match action {
                AgentBenchAction::TestPointAdd { place: StatedPlace::Graph { instance, contact }, statement, .. } => {
                    (format!("a test point \"{contact}\" at {instance}"), statement)
                }
                AgentBenchAction::TestPointAdd { place: StatedPlace::Label(label), statement, .. } => {
                    (format!("a test point \"{label}\" that is not in the graph"), statement)
                }
                AgentBenchAction::Assign { channel, test_point, statement, .. } => {
                    (format!("that SDS3034X HD {channel} is on \"{test_point}\""), statement)
                }
                _ => return Ok(None),
            };
            if self.already_recorded.load(Ordering::Relaxed) {
                return Ok(Some(RecordingQuestion { text: None, shown: Default::default() }));
            }
            Ok(Some(RecordingQuestion {
                text: Some(format!("Record {subject}? You said: \"{statement}\"")),
                shown: Default::default(),
            }))
        }

        fn run(
            &self,
            conversation: &str,
            action: AgentBenchAction,
            cancelled: Arc<AtomicBool>,
            cx: &mut App,
        ) -> Result<Task<Result<String, String>>, String> {
            let call = match &action {
                AgentBenchAction::Discover => "discover".to_owned(),
                AgentBenchAction::Measure { instrument, channel, quantity } => format!("measure {instrument} {channel} {quantity}"),
                AgentBenchAction::WatchStart { instrument, channel, quantity, chart } => match chart {
                    Some(chart) => format!("watch_start {instrument} {channel} {quantity} {}", chart.name()),
                    None => format!("watch_start {instrument} {channel} {quantity}"),
                },
                AgentBenchAction::Chart { instrument, channel, quantity, chart, window_seconds } => format!(
                    "chart {instrument} {channel} {quantity} {} {}",
                    chart.map_or("-".to_owned(), ChartType::name),
                    window_seconds.map_or("-".to_owned(), |seconds| seconds.to_string())
                ),
                AgentBenchAction::WatchStop { instrument, channel, quantity } => format!("watch_stop {instrument} {channel} {quantity}"),
                AgentBenchAction::Release { instrument } => format!("release {instrument}"),
                AgentBenchAction::TestPointAdd { place: StatedPlace::Graph { instance, contact }, statement, .. } => {
                    format!("test_point_add {instance} {contact} \"{statement}\"")
                }
                AgentBenchAction::TestPointAdd { place: StatedPlace::Label(label), statement, .. } => {
                    format!("test_point_add label {label} \"{statement}\"")
                }
                AgentBenchAction::Assign { instrument, channel, test_point, reference, statement, .. } => format!(
                    "assign {instrument} {channel} {test_point} {} \"{statement}\"",
                    reference.as_deref().unwrap_or("-")
                ),
            };
            self.calls.lock().map_err(|error| error.to_string())?.push(call.clone());
            if let AgentBenchAction::TestPointAdd { consent, .. } | AgentBenchAction::Assign { consent, .. } = &action {
                self.answered.lock().map_err(|error| error.to_string())?.push(consent.engineer_answered);
            }
            if matches!(action, AgentBenchAction::Measure { .. }) && self.hold_measure.load(Ordering::Relaxed) {
                let (send, receive) = oneshot::channel();
                *self.held.lock().map_err(|error| error.to_string())? = Some((cancelled, send));
                return Ok(cx.background_executor().spawn(async move { receive.await.map_err(|_| "dropped".to_owned())? }));
            }
            Ok(Task::ready(Ok(json!({"did": call, "conversation": conversation}).to_string())))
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

    fn tool(bench: &Arc<FakeBench>) -> Arc<BenchTool> {
        Arc::new(BenchTool { bench: Box::new(bench.clone()), conversation: "conversation-1".into() })
    }

    fn calls(bench: &FakeBench) -> Vec<String> {
        bench.calls.lock().map(|calls| calls.clone()).unwrap_or_default()
    }

    fn answer(option: &str) -> acp_thread::SelectedPermissionOutcome {
        let kind = if option == "allow" { acp::PermissionOptionKind::AllowOnce } else { acp::PermissionOptionKind::RejectOnce };
        acp_thread::SelectedPermissionOutcome::new(acp::PermissionOptionId::new(option), kind)
    }

    #[gpui::test]
    async fn every_action_reaches_the_bench_and_returns_its_answer(cx: &mut TestAppContext) {
        init(settings::ToolPermissionMode::Confirm, cx);
        let bench = Arc::new(FakeBench::default());
        let reads = [
            (input(BenchAction::Status), "status 0 8"),
            (input(BenchAction::Discover), "discover"),
            (reading(BenchAction::Measure), "measure scope/Siglent/SDS/1 CH1 vpp"),
        ];
        for (given, call) in reads {
            let (stream, _events) = ToolCallEventStream::test();
            let result = cx.update(|cx| tool(&bench).run(ToolInput::resolved(given), stream, cx)).await;
            let answer = result.expect("a read needs no approval");
            assert!(answer.contains("conversation-1"), "{answer}");
            assert_eq!(calls(&bench).last().map(String::as_str), Some(call));
        }
        let held = [
            (reading(BenchAction::WatchStart), "watch_start scope/Siglent/SDS/1 CH1 vpp"),
            (reading(BenchAction::WatchStop), "watch_stop scope/Siglent/SDS/1 CH1 vpp"),
            (BenchInput { instrument: Some("scope/Siglent/SDS/1".into()), ..input(BenchAction::Release) }, "release scope/Siglent/SDS/1"),
        ];
        for (given, call) in held {
            let (stream, mut events) = ToolCallEventStream::test();
            let running = cx.update(|cx| tool(&bench).run(ToolInput::resolved(given), stream, cx));
            let prompt = events.expect_authorization().await;
            assert_ne!(calls(&bench).last().map(String::as_str), Some(call), "nothing runs before the engineer answers");
            prompt.response.send(answer("allow")).ok();
            let answer = running.await.expect("approved");
            assert!(answer.contains(call), "{answer}");
            assert_eq!(calls(&bench).last().map(String::as_str), Some(call));
        }
    }

    #[gpui::test]
    async fn a_recording_quotes_the_engineer_and_runs_only_when_allowed_once(cx: &mut TestAppContext) {
        init(settings::ToolPermissionMode::Confirm, cx);
        let bench = Arc::new(FakeBench::default());
        let labelled = BenchInput { instance: None, contact: None, label: Some("SOUNDER_DRV at PD11".into()), ..graph_point() };
        let recordings = [
            (graph_point(), "test_point_add root/Controller/U3 PD11", "Record a test point \"PD11\" at root/Controller/U3?"),
            (labelled, "test_point_add label SOUNDER_DRV at PD11", "Record a test point \"SOUNDER_DRV at PD11\" that is not in the graph?"),
            (
                BenchInput { reference: Some("tp-0000ef01".into()), ..hookup() },
                "assign scope/Siglent/SDS3034X HD/S1 CH1 tp-0000abcd tp-0000ef01",
                "Record that SDS3034X HD CH1 is on \"tp-0000abcd\"?",
            ),
        ];
        for (given, call, question) in recordings {
            let (stream, mut events) = ToolCallEventStream::test();
            let running = cx.update(|cx| tool(&bench).run(ToolInput::resolved(given.clone()), stream, cx));
            let prompt = events.expect_authorization().await;
            let agent_client_protocol::schema::MaybeUndefined::Value(title) = prompt.tool_call.title.clone() else {
                panic!("the prompt has a title");
            };
            assert_eq!(title, format!("{question} You said: \"{STATED}\""));
            let acp_thread::PermissionOptions::Flat(options) = &prompt.options else {
                panic!("a flat Allow once / Deny choice");
            };
            let kinds: Vec<_> = options.iter().map(|option| option.kind.clone()).collect();
            assert_eq!(kinds, [acp::PermissionOptionKind::AllowOnce, acp::PermissionOptionKind::RejectOnce], "no always-allow");
            assert!(!calls(&bench).iter().any(|made| made.starts_with(call)), "nothing is recorded before the answer");
            prompt.response.send(answer("allow")).ok();
            let recorded = running.await.expect("allowed");
            assert!(recorded.contains(call) && recorded.contains(STATED), "{recorded}");

            let (stream, mut events) = ToolCallEventStream::test();
            let running = cx.update(|cx| tool(&bench).run(ToolInput::resolved(given), stream, cx));
            let before = calls(&bench).len();
            events.expect_authorization().await.response.send(answer("deny")).ok();
            assert!(running.await.expect_err("declined").contains("declined"));
            assert_eq!(calls(&bench).len(), before, "a declined recording records nothing");
        }

        // What is recorded already is answered without asking.
        bench.already_recorded.store(true, Ordering::Relaxed);
        let (stream, _events) = ToolCallEventStream::test();
        let answered = cx.update(|cx| tool(&bench).run(ToolInput::resolved(hookup()), stream, cx)).await;
        assert!(answered.expect("nothing to ask").contains("assign"));

        // Settings that allow the tool stand in for the engineer's click.
        bench.already_recorded.store(false, Ordering::Relaxed);
        init(settings::ToolPermissionMode::Allow, cx);
        let before = calls(&bench).len();
        let (stream, _events) = ToolCallEventStream::test();
        let unasked = cx.update(|cx| tool(&bench).run(ToolInput::resolved(graph_point()), stream, cx)).await;
        assert!(unasked.expect("allowed by settings").contains(STATED));
        assert_eq!(calls(&bench).len(), before + 1, "recorded without a prompt");
        let answered = bench.answered.lock().map(|answered| answered.clone()).unwrap_or_default();
        assert_eq!(answered.last(), Some(&false), "no engineer answered, so nothing is confirmed");
        assert!(answered.iter().take(3).all(|answered| *answered), "the allowed prompts were answered: {answered:?}");

        // A denial in settings holds for a recording too.
        init(settings::ToolPermissionMode::Deny, cx);
        let before = calls(&bench).len();
        let (stream, _events) = ToolCallEventStream::test();
        let refused = cx.update(|cx| tool(&bench).run(ToolInput::resolved(graph_point()), stream, cx)).await;
        assert!(refused.is_err());
        assert_eq!(calls(&bench).len(), before);
    }

    #[gpui::test]
    async fn a_watch_is_asked_each_time_unless_settings_allow_the_tool(cx: &mut TestAppContext) {
        init(settings::ToolPermissionMode::Confirm, cx);
        let bench = Arc::new(FakeBench::default());
        let (stream, mut events) = ToolCallEventStream::test();
        let running = cx.update(|cx| tool(&bench).run(ToolInput::resolved(reading(BenchAction::WatchStart)), stream, cx));
        let prompt = events.expect_authorization().await;
        prompt.response.send(answer("deny")).ok();
        let refused = running.await.expect_err("the engineer declined");
        assert!(refused.contains("declined"), "{refused}");
        assert!(calls(&bench).is_empty());

        // The agent panel's YOLO toggle sets this: the watch starts without a prompt.
        init(settings::ToolPermissionMode::Allow, cx);
        let (stream, _events) = ToolCallEventStream::test();
        let started = cx.update(|cx| tool(&bench).run(ToolInput::resolved(reading(BenchAction::WatchStart)), stream, cx)).await;
        assert!(started.is_ok(), "{started:?}");
        assert_eq!(calls(&bench).len(), 1);
    }

    #[gpui::test]
    async fn a_denial_in_settings_holds_before_and_after_the_prompt(cx: &mut TestAppContext) {
        init(settings::ToolPermissionMode::Deny, cx);
        let bench = Arc::new(FakeBench::default());
        let (stream, _events) = ToolCallEventStream::test();
        let refused = cx
            .update(|cx| tool(&bench).run(ToolInput::resolved(input(BenchAction::Discover)), stream, cx))
            .await;
        assert!(refused.is_err());
        // Denied while the prompt is open: the approval no longer counts.
        init(settings::ToolPermissionMode::Confirm, cx);
        let (stream, mut events) = ToolCallEventStream::test();
        let running = cx.update(|cx| tool(&bench).run(ToolInput::resolved(reading(BenchAction::WatchStart)), stream, cx));
        let prompt = events.expect_authorization().await;
        init(settings::ToolPermissionMode::Deny, cx);
        prompt.response.send(answer("allow")).ok();
        assert!(running.await.is_err());
        assert!(calls(&bench).is_empty());
    }

    #[gpui::test]
    async fn stopping_the_turn_ends_an_open_prompt_and_a_running_reading(cx: &mut TestAppContext) {
        init(settings::ToolPermissionMode::Confirm, cx);
        let bench = Arc::new(FakeBench::default());
        let (stream, mut events, mut stop) = ToolCallEventStream::test_with_cancellation();
        let running = cx.update(|cx| tool(&bench).run(ToolInput::resolved(reading(BenchAction::WatchStart)), stream, cx));
        let _prompt = events.expect_authorization().await;
        ToolCallEventStream::signal_cancellation_with_sender(&mut stop);
        let stopped = running.await.expect_err("stopped while asking");
        assert!(stopped.contains("stopped"), "{stopped}");
        assert!(calls(&bench).is_empty());

        bench.hold_measure.store(true, Ordering::Relaxed);
        let (stream, _events, mut stop) = ToolCallEventStream::test_with_cancellation();
        let running = cx.update(|cx| tool(&bench).run(ToolInput::resolved(reading(BenchAction::Measure)), stream, cx));
        cx.run_until_parked();
        ToolCallEventStream::signal_cancellation_with_sender(&mut stop);
        cx.run_until_parked();
        let (cancelled, send) = bench.held.lock().ok().and_then(|mut held| held.take()).expect("the reading started");
        assert!(cancelled.load(Ordering::Relaxed), "the bench is told to stop the reading");
        send.send(Err("The bench request was cancelled".into())).ok();
        assert!(running.await.is_err());
    }
}