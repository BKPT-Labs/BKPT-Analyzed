// SPDX-License-Identifier: GPL-3.0-or-later

use super::{
    Assembly, Binding, ContactKind, Endpoint, SystemGraphView,
    topology::Topology,
    view_file::{self, Place, RememberedInstrument, TestPointOp, ViewFile},
};
use gpui::{prelude::*, *};
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    rc::Rc,
    sync::Arc,
};
use ui::{ContextMenu, right_click_menu};
use util::ResultExt as _;

/// One test point as the Instruments panel and the graph list it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TestPointRow {
    pub(crate) id: String,
    pub(crate) label: String,
    /// "Flight controller › U3 · PA1", "net VBAT", "label only" or why the
    /// point is not in the open graph.
    pub(crate) location: String,
    /// The contact it is on, when it is on one.
    pub(crate) place: Option<Place>,
    pub(crate) physical: bool,
    /// Instrument and channel of each channel on it.
    pub(crate) channels: Vec<(String, String)>,
    /// The engineer's words the agent recorded the point or a channel on it
    /// from, one line each, for the Instruments list's tooltip. Shared, so
    /// a row's render clones a handle, not the text.
    pub(crate) stated_to_agent: Option<SharedString>,
}

/// What the graph shows on a contact with a test point: a compact line that
/// never repeats the contact's name, and the whole text for its tooltip.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Marker {
    pub(super) short: SharedString,
    pub(super) full: SharedString,
}

pub(super) type Markers = Rc<HashMap<(String, String), Marker>>;

/// The test point list, kept for the overlay and graph revisions it was
/// built from, and the graph markers, kept for the overlay and the bench
/// repaint they show, so a repaint never rebuilds either.
#[derive(Default)]
pub(super) struct Cache {
    built: RefCell<Option<(std::sync::Weak<ViewFile>, Option<std::sync::Weak<Assembly>>, Rc<[TestPointRow]>)>>,
    markers: RefCell<Option<(std::sync::Weak<ViewFile>, u64, Markers)>>,
    /// Counts the bench repaints this view was told of.
    pub(super) bench_revision: std::cell::Cell<u64>,
}

fn place_endpoint(place: &Place) -> Endpoint {
    Endpoint {
        instance: place.occurrence.clone(),
        contact: place.contact.clone(),
    }
}

pub(super) fn place_of(assembly: &Assembly, endpoint: &Endpoint) -> Place {
    let net = assembly
        .scene(&endpoint.instance)
        .and_then(|scene| scene.contacts.iter().find(|contact| contact.id == endpoint.contact))
        .is_some_and(|contact| contact.kind == ContactKind::Net);
    Place {
        occurrence: endpoint.instance.clone(),
        contact: endpoint.contact.clone(),
        net,
    }
}

/// The label a new test point on a contact gets: the contact's own label.
pub(super) fn contact_label(assembly: &Assembly, endpoint: &Endpoint) -> String {
    assembly
        .scene(&endpoint.instance)
        .and_then(|scene| scene.contacts.iter().find(|contact| contact.id == endpoint.contact))
        .map(|contact| {
            if contact.label.is_empty() {
                contact.id.clone()
            } else {
                contact.label.clone()
            }
        })
        .unwrap_or_else(|| endpoint.contact.clone())
}

fn location(place: Option<&Place>, assembly: Option<&Assembly>, topology: Option<&Topology>) -> String {
    let Some(place) = place else {
        return "label only".to_owned();
    };
    let (Some(assembly), Some(topology)) = (assembly, topology) else {
        return format!("{} · {} (open its graph to see it)", place.occurrence, place.contact);
    };
    if assembly.scene(&place.occurrence).is_none() {
        return format!("{} · {} (not in this graph)", place.occurrence, place.contact);
    }
    let contact = contact_label(assembly, &place_endpoint(place));
    if place.net {
        return format!("net {contact}");
    }
    let path = topology
        .path(&place.occurrence)
        .map(|path| {
            path.iter()
                .skip(1)
                .map(|id| topology.layer_label(id))
                .collect::<Vec<_>>()
                .join(" › ")
        })
        .filter(|path| !path.is_empty())
        .unwrap_or_else(|| topology.layer_label(&place.occurrence).to_owned());
    format!("{path} · {contact}")
}

fn rows(view: &ViewFile, assembly: Option<&Assembly>, topology: Option<&Topology>) -> Vec<TestPointRow> {
    view.known_test_points()
        .map(|point| {
            let on_point = || view.known_assignments().filter(|assignment| assignment.test_point == point.id);
            let stated: Vec<String> = point
                .stated_to_agent
                .iter()
                .map(|statement| format!("Recorded by the agent from the engineer's words: \"{statement}\""))
                .chain(on_point().filter_map(|assignment| {
                    let statement = assignment.stated_to_agent.as_ref()?;
                    let model = crate::bench_runtime::model_from_id(&assignment.instrument)
                        .unwrap_or_else(|| assignment.instrument.clone());
                    Some(format!(
                        "{model} {} recorded by the agent from the engineer's words: \"{statement}\"",
                        assignment.channel
                    ))
                }))
                .collect();
            TestPointRow {
                id: point.id.clone(),
                label: point.label.clone(),
                location: location(point.at.as_ref(), assembly, topology),
                place: point.at.clone(),
                physical: point.at.as_ref().is_some_and(|place| !place.net),
                channels: on_point()
                    .map(|assignment| (assignment.instrument.clone(), assignment.channel.clone()))
                    .collect(),
                stated_to_agent: (!stated.is_empty()).then(|| stated.join("\n").into()),
            }
        })
        .collect()
}

/// The leads the engineer confirmed in this session, the tip and the
/// reference separately, each by the test point it was confirmed on. A
/// hookup read from disk, or one a reloaded or undone view put on another
/// point, is saved, not confirmed, until the engineer chooses its point again.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Confirmed {
    tips: HashSet<(String, String, String)>,
    references: HashSet<(String, String, String)>,
}

impl Confirmed {
    /// Notes what an edit by the engineer declared, as `next`, the view the
    /// edit made, holds it.
    pub(super) fn note(&mut self, op: &TestPointOp, next: &ViewFile) {
        let lead = |instrument: &str, channel: &str| (instrument.to_owned(), channel.to_owned());
        let of = |set: &mut HashSet<(String, String, String)>, (instrument, channel): (String, String)| {
            set.retain(|(kept, on, _)| !(*kept == instrument && *on == channel));
        };
        match op {
            TestPointOp::Assign { instrument, channel, test_point, .. } => {
                of(&mut self.tips, lead(instrument, channel));
                match (test_point, next.assignment(instrument, channel)) {
                    (Some(_), Some(assignment)) => {
                        self.tips.insert((instrument.clone(), channel.clone(), assignment.test_point.clone()));
                    }
                    _ => of(&mut self.references, lead(instrument, channel)),
                }
            }
            TestPointOp::AddAssigned { instrument, channel, .. } => {
                of(&mut self.tips, lead(instrument, channel));
                if let Some(assignment) = next.assignment(instrument, channel) {
                    self.tips.insert((instrument.clone(), channel.clone(), assignment.test_point.clone()));
                }
            }
            // The engineer allowed it in this session, from their own words.
            TestPointOp::AssignStated { instrument, channel, test_point, reference, .. } => {
                of(&mut self.tips, lead(instrument, channel));
                of(&mut self.references, lead(instrument, channel));
                self.tips.insert((instrument.clone(), channel.clone(), test_point.clone()));
                if let Some(reference) = reference {
                    self.references.insert((instrument.clone(), channel.clone(), reference.clone()));
                }
            }
            TestPointOp::Reference { instrument, channel, reference } => {
                of(&mut self.references, lead(instrument, channel));
                if let Some(reference) = reference {
                    self.references.insert((instrument.clone(), channel.clone(), reference.clone()));
                }
            }
            TestPointOp::Add { .. } | TestPointOp::AddStated { .. } | TestPointOp::Remove { .. } => {}
        }
    }

    fn tip(&self, instrument: &str, channel: &str, point: &str) -> bool {
        self.tips.contains(&(instrument.to_owned(), channel.to_owned(), point.to_owned()))
    }

    fn reference(&self, instrument: &str, channel: &str, point: &str) -> bool {
        self.references.contains(&(instrument.to_owned(), channel.to_owned(), point.to_owned()))
    }

    /// Changes whenever a confirmation does, for the bench's placement revision.
    pub(crate) fn fingerprint(&self) -> u64 {
        use std::hash::{Hash as _, Hasher as _};
        let mut leads: Vec<(u8, &(String, String, String))> = self
            .tips
            .iter()
            .map(|lead| (0, lead))
            .chain(self.references.iter().map(|lead| (1, lead)))
            .collect();
        leads.sort();
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        leads.hash(&mut hasher);
        hasher.finish()
    }
}

/// Whether a saved place still is in the graph as it was saved: its
/// occurrence has the contact, and the contact is still a net or a pin as
/// it was, and it exists (it is not planned). A place that is not is kept as
/// an unresolved point and never published as a physical binding.
pub(super) fn resolves(place: &Place, assembly: &Assembly) -> bool {
    assembly
        .scene(&place.occurrence)
        .and_then(|scene| scene.contacts.iter().find(|contact| contact.id == place.contact))
        .is_some_and(|contact| (contact.kind == ContactKind::Net) == place.net)
        && assembly.operational_contact(&place_endpoint(place))
}

/// The one lookup of where each channel's leads are, for queries, readings
/// and drawing: the overlay's assignments on points that resolve in the
/// graph. A label-only point has no contact, so it has no binding.
pub(super) fn effective_bindings(view: &ViewFile, assembly: Option<&Assembly>, confirmed: &Confirmed) -> Vec<Binding> {
    let Some(assembly) = assembly else {
        return Vec::new();
    };
    view
        .known_assignments()
        .filter_map(|assignment| {
            let at = view
                .test_point(&assignment.test_point)?
                .at
                .as_ref()
                .filter(|at| resolves(at, assembly))?;
            let reference = assignment
                .reference
                .as_ref()
                .and_then(|id| view.test_point(id)?.at.as_ref())
                .filter(|place| !place.net && resolves(place, assembly))
                .map(place_endpoint);
            let (instrument, channel) = (&assignment.instrument, &assignment.channel);
            Some(Binding {
                reference_confirmed: reference.is_some()
                    && assignment
                        .reference
                        .as_ref()
                        .is_some_and(|point| confirmed.reference(instrument, channel, point)),
                reference,
                provenance: Some(if assignment.stated_to_agent.is_some() {
                    "Engineer statement recorded by the agent".into()
                } else {
                    "Engineer declaration".into()
                }),
                confirmed: confirmed.tip(instrument, channel, &assignment.test_point),
                instrument: assignment.instrument.clone(),
                channel: assignment.channel.clone(),
                net_only: at.net,
                tip: place_endpoint(at),
            })
        })
        .collect()
}

/// What a reading records about where its channel was when the request
/// was admitted. Moving a lead later never changes it.
pub(super) fn placement_description(
    view: &ViewFile,
    assembly: Option<&Assembly>,
    confirmed: &Confirmed,
    instrument: &str,
    channel: &str,
) -> Value {
    let assignment = view.assignment(instrument, channel);
    let point = assignment.and_then(|assignment| view.test_point(&assignment.test_point));
    let reference = assignment
        .and_then(|assignment| assignment.reference.as_ref())
        .and_then(|id| view.test_point(id));
    let binding = effective_bindings(view, assembly, confirmed)
        .into_iter()
        .find(|binding| binding.instrument == instrument && binding.channel == channel);
    let label = point.map(|point| point.label.clone()).or_else(|| {
        let binding = binding.as_ref()?;
        assembly.map(|assembly| contact_label(assembly, &binding.tip))
    });
    let net = binding.as_ref().map(|binding| binding.net_only);
    let record = |point: &view_file::TestPoint| {
        json!({
            "id": point.id,
            "label": point.label,
            "at": point.at.as_ref().map(|at| json!({"instance": at.occurrence, "contact": at.contact, "net": at.net})),
            "resolved": point.at.as_ref().is_some_and(|at| assembly.is_some_and(|assembly| resolves(at, assembly))),
        })
    };
    json!({
        "assembly": assembly.map(|assembly| &assembly.name),
        "root_instance": assembly.map(|assembly| &assembly.root),
        "basis": assembly.map(|assembly| &assembly.basis),
        "binding": binding.as_ref().map(super::query::binding_description),
        "test_point": point.map(record),
        "reference_point": reference.map(record),
        "tip_label": label.clone().filter(|_| net == Some(false) || (net.is_none() && point.is_some_and(|point| point.at.is_none()))),
        "net_label": label.filter(|_| net == Some(true)),
    })
}
/// What `bkpt_bench status` adds from the overlay, from the document's view,
/// its test point rows and what the engineer confirmed in this session.
fn overlay_status(
    view: &ViewFile,
    rows: &[TestPointRow],
    confirmed: &Confirmed,
    loading: bool,
    online: &dyn Fn(&str) -> bool,
    offset: usize,
    limit: usize,
) -> Value {
    let points: Vec<Value> = rows
        .iter()
        .skip(offset)
        .take(limit)
        .map(|row| {
            json!({
                "id": row.id,
                "label": row.label,
                "location": row.location,
                "assigned": !row.channels.is_empty(),
                "stated_to_agent": view.test_point(&row.id).and_then(|point| point.stated_to_agent.as_ref()),
            })
        })
        .collect();
    // Each collection is paged on its own, so a page always fits the reply.
    let assignment_total = view.known_assignments().count();
    let assignments: Vec<Value> = view
        .known_assignments()
        .skip(offset)
        .take(limit)
        .map(|assignment| {
            let mut item = assignment_item(view, assignment);
            item["instrument_found"] = json!(online(&assignment.instrument));
            item["confirmed"] = json!(confirmed.tip(&assignment.instrument, &assignment.channel, &assignment.test_point));
            item
        })
        .collect();
    let remembered_total = view.remembered_instruments().count();
    let remembered: Vec<Value> = view
        .remembered_instruments()
        .skip(offset)
        .take(limit)
        .map(|saved| json!({"id": saved.id, "label": saved.label, "channels": saved.channels, "found": online(&saved.id)}))
        .collect();
    json!({
        "loading": loading,
        "test_points": {"total": rows.len(), "offset": offset, "items": points},
        "assignments": {"total": assignment_total, "offset": offset, "items": assignments},
        "remembered_instruments": {"total": remembered_total, "offset": offset, "items": remembered},
    })
}

fn assignment_item(view: &ViewFile, assignment: &view_file::Assignment) -> Value {
    let label = |id: &str| view.test_point(id).map(|point| json!({"id": point.id, "label": point.label}));
    json!({
        "instrument": assignment.instrument,
        "channel": assignment.channel,
        "test_point": label(&assignment.test_point),
        "reference": assignment.reference.as_deref().and_then(label),
        "stated_to_agent": assignment.stated_to_agent,
    })
}

fn point_item(point: &view_file::TestPoint, location: &str) -> Value {
    json!({
        "id": point.id,
        "label": point.label,
        "location": location,
        "at": point.at.as_ref().map(|at| json!({"instance": at.occurrence, "contact": at.contact, "net": at.net})),
        "stated_to_agent": point.stated_to_agent,
    })
}

/// Where the agent records a test point: a contact of the open graph, by the
/// instance and contact ids `bkpt_system` reports, or a typed label that is
/// not in the graph.
#[derive(Clone, Debug, PartialEq)]
pub enum StatedPlace {
    Graph { instance: String, contact: String },
    Label(String),
}

/// A hookup the agent asks to record, checked against the document.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum StatedEdit {
    /// It is recorded already: the reply, with nothing to ask.
    Recorded(Value),
    /// What the engineer is asked to record, and the edit that records it.
    Ask { subject: String, op: TestPointOp },
}

/// The document a recording was checked in and the edit its question showed.
/// Empty when it was never checked.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ShownRecording {
    document: Option<String>,
    op: Option<TestPointOp>,
}

impl ShownRecording {
    pub(crate) fn of(document: String, op: TestPointOp) -> Self {
        Self { document: Some(document), op: Some(op) }
    }

    /// Checked in `document` and found recorded there already: nothing to ask.
    pub(crate) fn recorded_in(document: String) -> Self {
        Self { document: Some(document), op: None }
    }
}

/// What the engineer is asked before a recording, if anything, and the
/// document and edit it was checked against.
pub struct RecordingQuestion {
    pub text: Option<String>,
    pub shown: ShownRecording,
}

/// What let a recording happen.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RecordingConsent {
    /// What the question showed, when one was built.
    pub shown: ShownRecording,
    /// The engineer answered the prompt. False when the tool permission
    /// settings allowed the recording without asking.
    pub engineer_answered: bool,
}

pub(crate) const CHANGED_WHILE_CONFIRMING: &str =
    "The open graph changed while this was being confirmed. Nothing was recorded.";

/// The edit to make now: only the one the question showed, in the document
/// it showed it in. What is recorded already needs no approval, but it is
/// answered only from the document the check was made in: another graph
/// holding the same contact is not the place the engineer stated.
pub(crate) fn approved_edit(shown: &ShownRecording, document: &str, planned: StatedEdit) -> Result<StatedEdit, String> {
    if shown.document.as_deref() != Some(document) {
        return Err(CHANGED_WHILE_CONFIRMING.to_owned());
    }
    match planned {
        StatedEdit::Recorded(value) => Ok(StatedEdit::Recorded(value)),
        StatedEdit::Ask { subject, op } if shown.op.as_ref() == Some(&op) => Ok(StatedEdit::Ask { subject, op }),
        StatedEdit::Ask { .. } => Err(CHANGED_WHILE_CONFIRMING.to_owned()),
    }
}

fn plan_stated_test_point(
    view: &ViewFile,
    assembly: Option<&Assembly>,
    topology: Option<&Topology>,
    place: StatedPlace,
    statement: String,
) -> Result<StatedEdit, String> {
    let (instance, contact) = match place {
        StatedPlace::Label(label) => {
            return Ok(StatedEdit::Ask {
                subject: format!("a test point \"{label}\" that is not in the graph"),
                op: TestPointOp::AddStated { label, at: None, statement },
            });
        }
        StatedPlace::Graph { instance, contact } => (instance, contact),
    };
    let Some(assembly) = assembly else {
        return Err(format!(
            "No System Graph is open, so {instance} · {contact} cannot be found. Open the graph that holds it, or record a label that is not in the graph."
        ));
    };
    let Some(scene) = assembly.scene(&instance) else {
        return Err(format!(
            "{instance} is not an occurrence of the open graph {}. Use the instance ids bkpt_system reports.",
            assembly.name
        ));
    };
    if !scene.contacts.iter().any(|candidate| candidate.id == contact) {
        return Err(format!(
            "{instance} has no contact {contact} in the open graph. Use the contact ids bkpt_system reports for it."
        ));
    }
    let endpoint = Endpoint { instance, contact };
    if !assembly.operational_contact(&endpoint) {
        return Err(format!(
            "{} · {} is planned and does not exist yet, so no test point can sit on it.",
            endpoint.instance, endpoint.contact
        ));
    }
    let at = place_of(assembly, &endpoint);
    let where_it_is = location(Some(&at), Some(assembly), topology);
    if let Some(existing) = view.test_point_at(&at) {
        return Ok(StatedEdit::Recorded(
            json!({"recorded": "test_point", "created": false, "test_point": point_item(existing, &where_it_is)}),
        ));
    }
    let label = contact_label(assembly, &endpoint);
    Ok(StatedEdit::Ask {
        subject: format!("a test point \"{label}\" at {where_it_is}"),
        op: TestPointOp::AddStated { label, at: Some(at), statement },
    })
}

fn plan_stated_assignment(
    view: &ViewFile,
    rows: &[TestPointRow],
    instrument: RememberedInstrument,
    channel: String,
    test_point: String,
    reference: Option<String>,
    statement: String,
) -> Result<StatedEdit, String> {
    if !instrument.channels.contains(&channel) {
        return Err(format!(
            "{} has no channel {channel}. Use the channel ids bkpt_bench status reports.",
            instrument.id
        ));
    }
    let row = |id: &str| {
        rows.iter().find(|row| row.id == id).ok_or_else(|| {
            format!("There is no test point {id}. Use the test point ids bkpt_bench status lists, or record one with test_point_add.")
        })
    };
    let point = row(&test_point)?;
    let reference_point = reference.as_deref().map(row).transpose()?;
    if let Some(net) = reference_point.filter(|reference| reference.place.as_ref().is_some_and(|place| place.net)) {
        return Err(format!(
            "\"{}\" is a net. A reference lead clips to a pin, a pad or a labelled point.",
            net.label
        ));
    }
    let model = Some(instrument.model.clone())
        .filter(|model| !model.is_empty())
        .or_else(|| crate::bench_runtime::model_from_id(&instrument.id))
        .unwrap_or_else(|| instrument.id.clone());
    if let Some(existing) = view.assignment(&instrument.id, &channel) {
        if existing.test_point == test_point && existing.reference == reference {
            return Ok(StatedEdit::Recorded(json!({"recorded": "assignment", "assignment": assignment_item(view, existing)})));
        }
        let on = view
            .test_point(&existing.test_point)
            .map_or_else(|| existing.test_point.clone(), |point| point.label.clone());
        return Err(format!(
            "{model} {channel} is already on \"{on}\". Only the engineer moves or removes a lead, in Instruments."
        ));
    }
    let describe = |row: &TestPointRow| match row.place {
        None => format!("\"{}\" (not in the graph)", row.label),
        Some(_) => format!("\"{}\" ({})", row.label, row.location),
    };
    let reference_text = reference_point.map_or_else(String::new, |reference| {
        format!(" with its reference on {}", describe(reference))
    });
    Ok(StatedEdit::Ask {
        subject: format!("that {model} {channel} is on {}{reference_text}", describe(point)),
        op: TestPointOp::AssignStated {
            instrument: instrument.id.clone(),
            channel,
            test_point,
            reference,
            remember: Some(instrument),
            statement,
        },
    })
}

/// What a recording by the agent left in the view, as its reply says it.
fn stated_reply(before: &ViewFile, after: &ViewFile, rows: &[TestPointRow], op: &TestPointOp) -> Option<Value> {
    match op {
        TestPointOp::AddStated { at, .. } => {
            let point = match at {
                Some(place) => after.test_point_at(place)?,
                None => after.known_test_points().last()?,
            };
            let where_it_is = rows.iter().find(|row| row.id == point.id).map(|row| row.location.as_str())?;
            Some(json!({
                "recorded": "test_point",
                "created": before.test_point(&point.id).is_none(),
                "test_point": point_item(point, where_it_is),
            }))
        }
        TestPointOp::AssignStated { instrument, channel, .. } => {
            let assignment = after.assignment(instrument, channel)?;
            Some(json!({"recorded": "assignment", "assignment": assignment_item(after, assignment)}))
        }
        _ => None,
    }
}

impl SystemGraphView {
    /// Every test point with where it is and which channels are on it.
    pub(crate) fn test_point_rows(&self) -> Rc<[TestPointRow]> {
        let view = &self.document.view;
        let current = |built: &(std::sync::Weak<ViewFile>, Option<std::sync::Weak<Assembly>>, Rc<[TestPointRow]>)| {
            built.0.as_ptr() == Arc::as_ptr(view)
                && match (&built.1, &self.assembly) {
                    (Some(kept), Some(assembly)) => kept.as_ptr() == Arc::as_ptr(assembly),
                    (None, None) => true,
                    _ => false,
                }
        };
        if let Some(built) = self.test_points.built.borrow().as_ref().filter(|built| current(built)) {
            return built.2.clone();
        }
        let topology = self.assembly.as_ref().map(|_| self.topology.latest().clone());
        let built: Rc<[TestPointRow]> = rows(view, self.assembly.as_deref(), topology.as_deref()).into();
        *self.test_points.built.borrow_mut() = Some((
            Arc::downgrade(view),
            self.assembly.as_ref().map(Arc::downgrade),
            built.clone(),
        ));
        built
    }

    /// The test point a channel is on, as its id and label.
    pub(crate) fn assigned_test_point(&self, instrument: &str, channel: &str) -> Option<(String, String)> {
        let view = &self.document.view;
        let assignment = view.assignment(instrument, channel)?;
        let point = view.test_point(&assignment.test_point)?;
        Some((point.id.clone(), point.label.clone()))
    }

    /// The reference a channel's other lead clips to, as its id and label.
    pub(crate) fn assigned_reference(&self, instrument: &str, channel: &str) -> Option<(String, String)> {
        let view = &self.document.view;
        let reference = view.assignment(instrument, channel)?.reference.as_ref()?;
        let point = view.test_point(reference)?;
        Some((point.id.clone(), point.label.clone()))
    }

    /// The test point on a contact of the graph.
    pub(super) fn test_point_on(&self, endpoint: &Endpoint) -> Option<(String, String)> {
        let point = self
            .document
            .view
            .test_point_on(&endpoint.instance, &endpoint.contact)?;
        Some((point.id.clone(), point.label.clone()))
    }

    /// Where each channel's leads are now, from the one effective lookup.
    pub(super) fn bindings(&self) -> Vec<Binding> {
        effective_bindings(&self.document.view, self.assembly.as_deref(), &self.confirmed)
    }

    /// The one way test points and their channels change: an edit of the
    /// view overlay, so it saves, undoes and marks the document like any
    /// other view edit. It needs no graph, so a label-only point can be
    /// added with none open; it then lasts for the session.
    pub(crate) fn edit_test_points(&mut self, op: TestPointOp, cx: &mut Context<Self>) -> Result<(), String> {
        self.apply_test_points(op, true, cx)
    }

    /// `confirms` is false for a recording the engineer did not answer:
    /// it changes the view without confirming any lead.
    fn apply_test_points(&mut self, op: TestPointOp, confirms: bool, cx: &mut Context<Self>) -> Result<(), String> {
        let before = self.confirmed.clone();
        match view_file::apply_test_points(&self.document.view, op.clone()) {
            Err(refusal) => {
                let message = refusal.to_string();
                self.error = Some(message.clone());
                cx.notify();
                Err(message)
            }
            Ok(next) if next == *self.document.view => {
                if confirms {
                    self.confirmed.note(&op, &next);
                }
                if self.confirmed != before {
                    cx.notify();
                }
                Ok(())
            }
            Ok(next) => {
                if confirms {
                    self.confirmed.note(&op, &next);
                }
                self.document.view = Arc::new(next);
                if self.assembly.is_none() {
                    self.document.graphless = true;
                }
                self.error = None;
                self.schedule_view_write(cx);
                cx.notify();
                Ok(())
            }
        }
    }

    /// What the engineer confirmed in this session.
    pub(crate) fn confirmed(&self) -> &Confirmed {
        &self.confirmed
    }

    /// The sidecar changed on disk while edits here were not saved: what
    /// both System Graph and Instruments say above Reload and Overwrite.
    pub(crate) fn view_conflict(&self) -> Option<String> {
        self.document.view_conflict.then(|| {
            self.document
                .view_path()
                .map(|path| {
                    format!(
                        "{} changed on disk. Reload it to use that version, or Overwrite to keep the view you have here.",
                        view_file::file_name(&path)
                    )
                })
                .unwrap_or_default()
        })
    }

    /// Whether a channel's hookup was read from disk and the engineer has not
    /// chosen its point again in this session.
    pub(crate) fn assignment_unconfirmed(&self, instrument: &str, channel: &str) -> bool {
        self.document
            .view
            .assignment(instrument, channel)
            .is_some_and(|assignment| !self.confirmed.tip(instrument, channel, &assignment.test_point))
    }

    /// Adds a typed, label-only test point and returns its id.
    pub(crate) fn add_label_test_point(&mut self, label: String, cx: &mut Context<Self>) -> Result<String, String> {
        self.edit_test_points(TestPointOp::Add { label, at: None }, cx)?;
        self.document
            .view
            .known_test_points()
            .last()
            .map(|point| point.id.clone())
            .ok_or_else(|| "The test point was not added.".to_owned())
    }

    /// Adds a test point on a contact of the open graph, named after it.
    pub(super) fn add_test_point(&mut self, endpoint: &Endpoint, cx: &mut Context<Self>) {
        let Some(assembly) = self.assembly.clone() else {
            return;
        };
        if !assembly.operational_contact(endpoint) {
            self.error = Some(format!("{} is planned and does not exist yet, so no test point can sit on it.", contact_label(&assembly, endpoint)));
            cx.notify();
            return;
        }
        let label = contact_label(&assembly, endpoint);
        let at = Some(place_of(&assembly, endpoint));
        self.edit_test_points(TestPointOp::Add { label, at }, cx).ok();
    }

    /// The marker a contact of the graph shows for its test point.
    pub(super) fn test_point_marker(&self, endpoint: &Endpoint, cx: &App) -> Option<Marker> {
        self.test_point_markers(cx)
            .get(&(endpoint.instance.clone(), endpoint.contact.clone()))
            .cloned()
    }

    /// Every marker of the graph by occurrence and contact: the diamond, each
    /// channel on the point and its newest value. Rebuilt only when the
    /// overlay changes or the bench repaints.
    pub(super) fn test_point_markers(&self, cx: &App) -> Markers {
        let view = &self.document.view;
        let revision = self.test_points.bench_revision.get();
        let kept = self
            .test_points
            .markers
            .borrow()
            .as_ref()
            .filter(|(built, at, _)| built.as_ptr() == Arc::as_ptr(view) && *at == revision)
            .map(|(_, _, markers)| markers.clone());
        let markers = match kept {
            Some(markers) => markers,
            None => {
                let bench = self.bench.read(cx);
                let session = self.document.session();
                let markers: Markers = Rc::new(
                    view.known_test_points()
                        .filter_map(|point| {
                            let at = point.at.as_ref()?;
                            let mut short = "◆".to_owned();
                            let mut full = format!("Test point {}", point.label);
                            for assignment in view.known_assignments().filter(|assignment| assignment.test_point == point.id) {
                                let value = bench.latest_value_on(
                                    &assignment.instrument,
                                    &assignment.channel,
                                    &point.id,
                                    &session,
                                );
                                let model = crate::bench_runtime::model_from_id(&assignment.instrument)
                                    .unwrap_or_else(|| assignment.instrument.clone());
                                short.push_str(&format!(" {}", assignment.channel));
                                full.push_str(&format!("\n{model} {}", assignment.channel));
                                match (value, bench.channel_unavailable(&assignment.instrument, &assignment.channel)) {
                                    (Some(value), None) => {
                                        short.push_str(&format!(" {value}"));
                                        full.push_str(&format!(": {value}"));
                                    }
                                    (_, Some(reason)) => {
                                        short.push_str(" n/a");
                                        full.push_str(&format!(": no value ({reason})"));
                                    }
                                    (None, None) => {}
                                }
                            }
                            let marker = Marker { short: short.into(), full: full.into() };
                            Some(((at.occurrence.clone(), at.contact.clone()), marker))
                        })
                        .collect(),
                );
                *self.test_points.markers.borrow_mut() =
                    Some((Arc::downgrade(view), revision, markers.clone()));
                markers
            }
        };
        markers
    }

    /// The instruments the overlay remembers, for the strip while they are
    /// not found on the bench.
    pub(crate) fn remembered_instruments(&self) -> Vec<RememberedInstrument> {
        self.document.view.remembered_instruments().cloned().collect()
    }

    /// Which channels are on a contact, for the explorer's caption.
    pub(super) fn test_point_caption(&self, endpoint: &Endpoint) -> Option<String> {
        let view = &self.document.view;
        let mut lines = Vec::new();
        for point in view.known_test_points() {
            let Some(at) = point.at.as_ref() else {
                continue;
            };
            let tip = at.occurrence == endpoint.instance && at.contact == endpoint.contact;
            for assignment in view.known_assignments() {
                let model = || {
                    crate::bench_runtime::model_from_id(&assignment.instrument)
                        .unwrap_or_else(|| assignment.instrument.clone())
                };
                if tip && assignment.test_point == point.id {
                    let role = if at.net { "net" } else { "tip" };
                    lines.push(format!("{} {} ({role}, {})", model(), assignment.channel, point.label));
                } else if assignment.reference.as_deref() == Some(point.id.as_str()) && tip {
                    lines.push(format!("{} {} (reference, {})", model(), assignment.channel, point.label));
                }
            }
            if tip && lines.is_empty() {
                lines.push(format!("Test point {}", point.label));
            }
        }
        (!lines.is_empty()).then(|| lines.join(", "))
    }

    /// What `bkpt_bench status` adds from the overlay: a page of test points,
    /// every assignment, including those of instruments not found now,
    /// the remembered instruments, and whether the document is still loading,
    /// when none of these are known yet.
    pub(crate) fn bench_overlay_status(&self, online: &dyn Fn(&str) -> bool, offset: usize, limit: usize) -> Value {
        overlay_status(
            &self.document.view,
            &self.test_point_rows(),
            &self.confirmed,
            self.document.opening_workspace,
            online,
            offset,
            limit,
        )
    }

    /// Why the agent may not record a hookup in this document now, the same
    /// states that pause or stop the engineer's edits.
    fn stated_refusal(&self) -> Result<(), String> {
        if self.document.opening_workspace {
            return Err("The System Graph is still opening. Try again once bkpt_bench status no longer reports loading.".into());
        }
        if let Some(conflict) = self.view_conflict() {
            return Err(format!(
                "{conflict} Nothing is recorded until the engineer chooses Reload or Overwrite in System Graph or Instruments."
            ));
        }
        if let Some(file) = &self.document.view.locked {
            return Err(view_file::Refusal::Locked { file: file.clone() }.to_string());
        }
        Ok(())
    }

    /// Checks a test point the agent asks to record against the open
    /// document. A place that already has a point is answered with it.
    pub(crate) fn plan_stated_test_point(&self, place: StatedPlace, statement: String) -> Result<StatedEdit, String> {
        self.stated_refusal()?;
        let topology = self.assembly.as_ref().map(|_| self.topology.latest().clone());
        plan_stated_test_point(&self.document.view, self.assembly.as_deref(), topology.as_deref(), place, statement)
    }

    /// Checks a channel assignment the agent asks to record against the
    /// open document. `instrument` is the instrument as Instruments lists it.
    pub(crate) fn plan_stated_assignment(
        &self,
        instrument: RememberedInstrument,
        channel: String,
        test_point: String,
        reference: Option<String>,
        statement: String,
    ) -> Result<StatedEdit, String> {
        self.stated_refusal()?;
        plan_stated_assignment(&self.document.view, &self.test_point_rows(), instrument, channel, test_point, reference, statement)
    }

    /// This document instance, which an engineer's approval of a recording
    /// is bound to.
    pub(crate) fn document_session(&self) -> String {
        self.document.session()
    }

    /// Records what was allowed, as an edit of the view like the engineer's,
    /// and answers once the view is saved with what is recorded and whether
    /// it reached the disk. Only an engineer who answered the prompt confirms
    /// the leads; a recording the settings allowed stays saved, not confirmed.
    pub(crate) fn record_stated(
        &mut self,
        op: TestPointOp,
        engineer_answered: bool,
        cx: &mut Context<Self>,
    ) -> Result<Task<Result<String, String>>, String> {
        self.stated_refusal()?;
        let before = self.document.view.clone();
        self.apply_test_points(op.clone(), engineer_answered, cx)?;
        let reply = stated_reply(&before, &self.document.view, &self.test_point_rows(), &op)
            .ok_or_else(|| "The hookup was not recorded.".to_owned())?;
        let saved = self.save_view_now(cx);
        Ok(cx.spawn(async move |_, _| {
            let persistence = saved.await.map_err(|error| {
                format!("{error} The hookup is recorded in this session but not saved.")
            })?;
            let mut reply = reply;
            reply["persistence"] = json!(persistence);
            Ok(reply.to_string())
        }))
    }

    /// The `test_points` listing of `bkpt_system`.
    pub(super) fn test_point_page(&self, offset: usize, limit: usize) -> anyhow::Result<Value> {
        let rows = self.test_point_rows();
        let page = rows
            .iter()
            .skip(offset)
            .take(limit)
            .map(|row| {
                json!({
                    "id": row.id,
                    "label": row.label,
                    "location": row.location,
                    "at": row.place.as_ref().map(|place| json!({
                        "instance": place.occurrence,
                        "contact": place.contact,
                        "net": place.net,
                    })),
                    "channels": row.channels.iter().map(|(instrument, channel)| json!({
                        "instrument": instrument,
                        "channel": channel,
                    })).collect::<Vec<_>>(),
                })
            })
            .collect();
        super::query::page(json!({"scope": "test_points"}), page, rows.len(), offset)
    }
}

/// An entry of a right-click menu that acts on the view.
pub(super) struct MenuChoice {
    pub(super) selector: String,
    pub(super) label: String,
    pub(super) action: Rc<dyn Fn(&mut SystemGraphView, &mut Window, &mut Context<SystemGraphView>)>,
}

/// Adds the test point menu to a pin, a wire, a net or a row of the graph.
/// `endpoints` lists the contacts it stands for when the menu opens: one for
/// a pin, the ends of a wire, the contacts of a net.
pub(super) fn with_test_point_menu(
    id: impl Into<ElementId>,
    trigger: impl IntoElement + 'static,
    endpoints: impl Fn(&mut SystemGraphView, Point<Pixels>) -> Vec<Endpoint> + 'static,
    cx: &mut Context<SystemGraphView>,
) -> impl IntoElement {
    with_test_point_menu_or(id, trigger, endpoints, |_, _| Vec::new(), cx)
}

/// The test point menu, or the `otherwise` entries where the pointer is on
/// no contact. The trigger takes every right-click it covers, so what lies
/// beneath it offers its menu through `otherwise`.
pub(super) fn with_test_point_menu_or(
    id: impl Into<ElementId>,
    trigger: impl IntoElement + 'static,
    endpoints: impl Fn(&mut SystemGraphView, Point<Pixels>) -> Vec<Endpoint> + 'static,
    otherwise: impl Fn(&mut SystemGraphView, Point<Pixels>) -> Vec<MenuChoice> + 'static,
    cx: &mut Context<SystemGraphView>,
) -> impl IntoElement {
    const LISTED: usize = 8;
    let handle = cx.weak_entity();
    right_click_menu::<ContextMenu>(id)
        .trigger(move |_, _, _| trigger)
        .maybe_menu(move |window, cx| {
            let mut choices: Vec<MenuChoice> = Vec::new();
            let items: Vec<(String, String, Option<Endpoint>, Option<String>)> = handle
                .update(cx, |view, _| {
                    let points = endpoints(view, window.mouse_position());
                    if points.is_empty() {
                        choices = otherwise(view, window.mouse_position());
                    }
                    let single = points.len() == 1;
                    let assembly = view.assembly.clone();
                    let mut items = Vec::new();
                    for (index, endpoint) in points.into_iter().take(LISTED).enumerate() {
                        let name = assembly
                            .as_deref()
                            .map(|assembly| contact_label(assembly, &endpoint))
                            .unwrap_or_else(|| endpoint.contact.clone());
                        match view.test_point_on(&endpoint) {
                            Some((id, label)) => {
                                items.push((
                                    format!("system-menu-remove-test-point-{index}"),
                                    if single { "Remove test point".to_owned() } else { format!("Remove test point {label}") },
                                    None,
                                    Some(id),
                                ));
                            }
                            // A planned point does not exist yet: no lead can sit on it.
                            None if assembly.as_deref().is_some_and(|assembly| !assembly.operational_contact(&endpoint)) => {}
                            None => items.push((
                                format!("system-menu-add-test-point-{index}"),
                                if single { "Add test point".to_owned() } else { format!("Add test point at {name}") },
                                Some(endpoint),
                                None,
                            )),
                        }
                    }
                    if items.iter().any(|(_, _, _, remove)| remove.is_some()) {
                        items.push(("system-menu-open-instruments".to_owned(), "Open Instruments".to_owned(), None, None));
                    }
                    items
                })
                .unwrap_or_default();
            let handle = handle.clone();
            if items.is_empty() && choices.is_empty() { return None; }
            Some(ContextMenu::build(window, cx, move |mut menu, _, _| {
                for choice in choices {
                    let handle = handle.clone();
                    let MenuChoice { selector, label, action } = choice;
                    menu = menu.custom_entry(
                        move |_, _| {
                            let selector = selector.clone();
                            div()
                                .id(SharedString::from(selector.clone()))
                                .debug_selector(move || selector.clone())
                                .child(label.clone())
                                .into_any_element()
                        },
                        move |window, cx| {
                            handle.update(cx, |view, cx| action(view, window, cx)).log_err();
                        },
                    );
                }
                for (selector, label, add, remove) in items {
                    let handle = handle.clone();
                    menu = menu.custom_entry(
                        {
                            let selector = selector.clone();
                            move |_, _| {
                                let selector = selector.clone();
                                div()
                                    .id(SharedString::from(selector.clone()))
                                    .debug_selector(move || selector.clone())
                                    .child(label.clone())
                                    .into_any_element()
                            }
                        },
                        move |_, cx| {
                            let (add, remove) = (add.clone(), remove.clone());
                            handle
                                .update(cx, |view, cx| match (add, remove) {
                                    (Some(endpoint), _) => view.add_test_point(&endpoint, cx),
                                    (None, Some(id)) => {
                                        view.edit_test_points(TestPointOp::Remove { id }, cx).ok();
                                    }
                                    (None, None) => {
                                        // The bench reads this view when it runs a job, so it is
                                        // never updated from inside this update.
                                        let bench = view.bench.clone();
                                        cx.defer(move |cx| bench.update(cx, |bench, cx| bench.reveal_instruments(cx)));
                                    }
                                })
                                .log_err();
                        },
                    );
                }
                menu
            }))
        })
}

#[cfg(test)]
mod tests {
    use super::super::view_file::{self, Entry, TestPointOp, ViewFile};
    use super::{Confirmed, effective_bindings, placement_description};
    use anyhow::Result;
    use serde_json::json;

    #[test]
    fn an_assigned_instrument_is_remembered_until_none_of_its_channels_is_assigned() -> anyhow::Result<()> {
        use super::super::view_file::RememberedInstrument;
        let refused = |error: view_file::Refusal| anyhow::anyhow!("{error}");
        let view = view_file::apply_test_points(
            &ViewFile::default(),
            TestPointOp::Add { label: "Rail".into(), at: None },
        )
        .map_err(refused)?;
        let id = view.known_test_points().next().map(|point| point.id.clone()).unwrap_or_default();
        let scope = RememberedInstrument {
            id: "scope/Siglent/SDS3034X HD/S1".into(),
            label: "Siglent SDS3034X HD".into(),
            model: "SDS3034X HD".into(),
            serial: "S1".into(),
            channels: vec!["CH1".into(), "CH2".into()],
            rest: Default::default(),
        };
        let assign = |view: &ViewFile, channel: &str, test_point: Option<String>| {
            view_file::apply_test_points(
                view,
                TestPointOp::Assign {
                    instrument: scope.id.clone(),
                    channel: channel.into(),
                    test_point,
                    remember: Some(scope.clone()),
                },
            )
        };
        let one = assign(&view, "CH1", Some(id.clone())).map_err(refused)?;
        let two = assign(&one, "CH2", Some(id.clone())).map_err(refused)?;
        assert_eq!(two.remembered_instruments().count(), 1);
        let back = view_file::parse(&view_file::to_bytes(&two)?).map_err(|error| anyhow::anyhow!("{error:?}"))?;
        assert_eq!(back.remembered_instruments().next(), Some(&scope));
        let less = assign(&two, "CH1", None).map_err(refused)?;
        assert_eq!(less.remembered_instruments().count(), 1);
        let none = assign(&less, "CH2", None).map_err(refused)?;
        assert_eq!(none.remembered_instruments().count(), 0);
        Ok(())
    }

    #[test]
    fn removing_a_test_point_unassigns_its_channels_and_a_label_needs_no_graph() -> Result<()> {
        let refused = |error: view_file::Refusal| anyhow::anyhow!("{error}");
        let view = view_file::apply_test_points(
            &ViewFile::default(),
            TestPointOp::Add { label: "Rail at J3".into(), at: None },
        )
        .map_err(refused)?;
        let id = view.known_test_points().next().map(|point| point.id.clone()).unwrap_or_default();
        let view = view_file::apply_test_points(
            &view,
            TestPointOp::Assign { instrument: "scope".into(), channel: "CH1".into(), test_point: Some(id.clone()), remember: None },
        )
        .map_err(refused)?;
        let confirmed = Confirmed::default();
        let placed = placement_description(&view, None, &confirmed, "scope", "CH1");
        assert_eq!(placed["test_point"]["label"], "Rail at J3");
        assert!(placed["binding"].is_null());
        assert!(effective_bindings(&view, None, &confirmed).is_empty());
        let removed = view_file::apply_test_points(&view, TestPointOp::Remove { id }).map_err(refused)?;
        assert!(removed.assignment("scope", "CH1").is_none());
        assert!(placement_description(&removed, None, &confirmed, "scope", "CH1")["test_point"].is_null());
        assert!(matches!(
            view_file::apply_test_points(&removed, TestPointOp::Add { label: " ".into(), at: None }),
            Err(view_file::Refusal::EmptyLabel)
        ));
        assert!(matches!(removed.test_points.first(), None | Some(Entry::Known(_))));
        Ok(())
    }

    /// The drone graph and a saved view with one hookup: CH1's tip on TP8,
    /// its reference on TP7.
    fn hooked() -> Result<(super::Assembly, ViewFile)> {
        let assembly = super::Assembly::parse(include_bytes!("drone.json"))?;
        let view = json!({
            "schema": "bkpt.system-view.v1",
            "test_points": [
                {"id": "tp-tip", "label": "TP8", "at": {"occurrence": "controller", "contact": "tp8"}},
                {"id": "tp-reference", "label": "TP7", "at": {"occurrence": "controller", "contact": "tp7"}}
            ],
            "assignments": [
                {"instrument": "demo.scope", "channel": "CH1", "test_point": "tp-tip", "reference": "tp-reference"}
            ]
        });
        let view = view_file::parse(&serde_json::to_vec(&view)?).map_err(|error| anyhow::anyhow!("{error:?}"))?;
        Ok((assembly, view))
    }

    #[test]
    fn a_reopened_hookup_is_saved_unconfirmed_until_each_lead_is_chosen_again() -> Result<()> {
        let (assembly, view) = hooked()?;
        let mut confirmed = Confirmed::default();
        let described = |view: &ViewFile, confirmed: &Confirmed| {
            placement_description(view, Some(&assembly), confirmed, "demo.scope", "CH1")["binding"].clone()
        };
        let reopened = described(&view, &confirmed);
        assert_eq!(reopened["placement"], "saved_unconfirmed");
        assert_eq!(reopened["reference_placement"], "saved_unconfirmed");
        assert_eq!(reopened["provenance"], "Engineer declaration");
        // Choosing the tip's point again confirms the tip, not the reference.
        let tip = view.assignment("demo.scope", "CH1").map(|assignment| assignment.test_point.clone());
        let again = TestPointOp::Assign { instrument: "demo.scope".into(), channel: "CH1".into(), test_point: tip, remember: None };
        let view = view_file::apply_test_points(&view, again.clone()).map_err(|error| anyhow::anyhow!("{error}"))?;
        confirmed.note(&again, &view);
        let tip_chosen = described(&view, &confirmed);
        assert_eq!(tip_chosen["placement"], "declared_this_session");
        assert_eq!(tip_chosen["reference_placement"], "saved_unconfirmed");
        assert_eq!(tip_chosen["provenance"], "Engineer declaration");
        let reference = view.assignment("demo.scope", "CH1").and_then(|assignment| assignment.reference.clone());
        confirmed.note(&TestPointOp::Reference { instrument: "demo.scope".into(), channel: "CH1".into(), reference }, &view);
        assert_eq!(described(&view, &confirmed)["reference_placement"], "declared_this_session");
        Ok(())
    }

    #[test]
    fn a_contact_that_is_gone_or_changed_kind_is_never_a_physical_binding() -> Result<()> {
        let refused = |error: view_file::Refusal| anyhow::anyhow!("{error}");
        let (_, view) = hooked()?;
        // Regenerated with the contact now a net: the saved pin no longer resolves.
        let mut saved = serde_json::to_value(super::Assembly::parse(include_bytes!("drone.json"))?)?;
        for scene in saved["scenes"].as_array_mut().into_iter().flatten() {
            for contact in scene["contacts"].as_array_mut().into_iter().flatten() {
                if contact["id"] == "tp8" {
                    contact["kind"] = json!("net");
                }
            }
        }
        let changed = super::Assembly::parse(&serde_json::to_vec(&saved)?)?;
        // And a point on a contact the regenerated graph no longer has.
        let gone = view_file::Place { occurrence: "controller".into(), contact: "tp-removed".into(), net: false };
        let view = view_file::apply_test_points(&view, TestPointOp::Add { label: "TP9".into(), at: Some(gone) })
            .map_err(refused)?;
        let gone = view.known_test_points().find(|point| point.label == "TP9").map(|point| point.id.clone());
        let view = view_file::apply_test_points(
            &view,
            TestPointOp::Assign { instrument: "demo.scope".into(), channel: "CH2".into(), test_point: gone, remember: None },
        )
        .map_err(refused)?;
        let bindings = effective_bindings(&view, Some(&changed), &Confirmed::default());
        assert!(bindings.is_empty(), "{} bindings", bindings.len());
        for (channel, label) in [("CH1", "TP8"), ("CH2", "TP9")] {
            let placed = placement_description(&view, Some(&changed), &Confirmed::default(), "demo.scope", channel);
            assert!(placed["binding"].is_null(), "{channel}");
            assert_eq!(placed["test_point"]["resolved"], false, "{channel}");
            assert_eq!(placed["test_point"]["label"], label, "the point is kept, unresolved");
        }
        Ok(())
    }

    #[test]
    fn a_typed_reference_is_recorded_by_id_and_label() -> Result<()> {
        let refused = |error: view_file::Refusal| anyhow::anyhow!("{error}");
        let (assembly, view) = hooked()?;
        let view = view_file::apply_test_points(&view, TestPointOp::Add { label: "chassis ground".into(), at: None })
            .map_err(refused)?;
        let ground = view
            .known_test_points()
            .find(|point| point.label == "chassis ground")
            .map(|point| point.id.clone());
        let view = view_file::apply_test_points(
            &view,
            TestPointOp::Reference { instrument: "demo.scope".into(), channel: "CH1".into(), reference: ground.clone() },
        )
        .map_err(refused)?;
        let placed = placement_description(&view, Some(&assembly), &Confirmed::default(), "demo.scope", "CH1");
        assert_eq!(placed["reference_point"]["id"], json!(ground));
        assert_eq!(placed["reference_point"]["label"], "chassis ground");
        assert!(placed["reference_point"]["at"].is_null());
        // A label has no contact, so the physical binding names no reference lead.
        assert!(placed["binding"]["reference"].is_null());
        Ok(())
    }

    #[test]
    fn a_net_and_a_pin_on_one_contact_stay_two_points() -> Result<()> {
        let net = view_file::Place { occurrence: "controller".into(), contact: "tp8".into(), net: true };
        let pin = view_file::Place { net: false, ..net.clone() };
        let refused = |error: view_file::Refusal| anyhow::anyhow!("{error}");
        let mut view = ViewFile::default();
        for place in [&net, &pin] {
            view = view_file::apply_test_points(&view, TestPointOp::Add { label: "TP8".into(), at: Some(place.clone()) })
                .map_err(refused)?;
        }
        let places: Vec<Option<view_file::Place>> = view.known_test_points().map(|point| point.at.clone()).collect();
        assert_eq!(places, [Some(net), Some(pin)]);
        Ok(())
    }

    #[test]
    fn label_points_added_with_no_graph_go_into_the_graph_that_opens() -> Result<()> {
        let refused = |error: view_file::Refusal| anyhow::anyhow!("{error}");
        let graphless = view_file::apply_test_points(&ViewFile::default(), TestPointOp::AddAssigned {
            label: "Rail at J3".into(),
            instrument: "scope".into(),
            channel: "CH1".into(),
            remember: None,
        })
        .map_err(refused)?;
        assert_eq!(graphless.known_test_points().count(), 1, "a typed label is one edit");
        let opened = view_file::apply_test_points(&ViewFile::default(), TestPointOp::Add { label: "TP8".into(), at: None })
            .map_err(refused)?;
        let carried = view_file::carry_labels(&graphless, &opened).map_err(|error| anyhow::anyhow!("{error}"))?;
        let labels: Vec<&str> = carried.known_test_points().map(|point| point.label.as_str()).collect();
        assert_eq!(labels, ["TP8", "Rail at J3"]);
        assert!(carried.assignment("scope", "CH1").is_some());
        Ok(())
    }

    #[test]
    fn a_confirmation_belongs_to_the_point_it_was_made_on_and_changes_the_revision() -> Result<()> {
        let refused = |error: view_file::Refusal| anyhow::anyhow!("{error}");
        let (assembly, view) = hooked()?;
        let tip = view.assignment("demo.scope", "CH1").map(|assignment| assignment.test_point.clone());
        let mut confirmed = Confirmed::default();
        let before = confirmed.fingerprint();
        let again = TestPointOp::Assign { instrument: "demo.scope".into(), channel: "CH1".into(), test_point: tip, remember: None };
        let view = view_file::apply_test_points(&view, again.clone()).map_err(refused)?;
        confirmed.note(&again, &view);
        assert_ne!(confirmed.fingerprint(), before, "a reconfirmed lead moves the placement revision");
        let declared = |view: &ViewFile, confirmed: &Confirmed| {
            placement_description(view, Some(&assembly), confirmed, "demo.scope", "CH1")["binding"]["placement"].clone()
        };
        assert_eq!(declared(&view, &confirmed), "declared_this_session");
        // A reloaded or undone view puts CH1 on another point: no longer confirmed.
        let moved = view_file::apply_test_points(&view, TestPointOp::Add { label: "TP7".into(), at: Some(view_file::Place {
            occurrence: "controller".into(), contact: "tp7".into(), net: false }) }).map_err(refused)?;
        let other = moved
            .known_test_points()
            .find(|point| point.label == "TP7")
            .map(|point| point.id.clone());
        let replaced = view_file::apply_test_points(
            &moved,
            TestPointOp::Assign { instrument: "demo.scope".into(), channel: "CH1".into(), test_point: other, remember: None },
        )
        .map_err(refused)?;
        assert_eq!(declared(&replaced, &confirmed), "saved_unconfirmed");
        Ok(())
    }

    #[test]
    fn labels_a_locked_or_full_view_cannot_take_are_refused_not_dropped() -> Result<()> {
        let refused = |error: view_file::Refusal| anyhow::anyhow!("{error}");
        let graphless = view_file::apply_test_points(&ViewFile::default(), TestPointOp::Add { label: "Rail".into(), at: None })
            .map_err(refused)?;
        let locked = ViewFile::locked("board.system.view.json".into());
        assert!(matches!(view_file::carry_labels(&graphless, &locked), Err(view_file::Refusal::Locked { .. })));
        let mut full = ViewFile::default();
        for number in 0..1024 {
            full = view_file::apply_test_points(&full, TestPointOp::Add { label: format!("P{number}"), at: None }).map_err(refused)?;
        }
        assert!(matches!(view_file::carry_labels(&graphless, &full), Err(view_file::Refusal::TooLarge)));
        Ok(())
    }

    const STATED: &str = "oscilloscope channel 1 probe on SOUNDER_DRV, ground clip on J3";

    fn scope() -> view_file::RememberedInstrument {
        view_file::RememberedInstrument {
            id: "scope/Siglent/SDS3034X HD/S1".into(),
            label: "Siglent SDS3034X HD".into(),
            model: "SDS3034X HD".into(),
            serial: "S1".into(),
            channels: vec!["CH1".into(), "CH2".into()],
            rest: Default::default(),
        }
    }

    /// Plans an edit, applies what it asks to record and returns the view
    /// and the reply, as the host does after the engineer allows it.
    fn record(view: &ViewFile, edit: super::StatedEdit) -> Result<(ViewFile, serde_json::Value)> {
        let super::StatedEdit::Ask { op, .. } = edit else {
            anyhow::bail!("nothing to ask");
        };
        let next = view_file::apply_test_points(view, op.clone()).map_err(|error| anyhow::anyhow!("{error}"))?;
        let rows = super::rows(&next, None, None);
        let reply = super::stated_reply(view, &next, &rows, &op).ok_or_else(|| anyhow::anyhow!("no reply"))?;
        Ok((next, reply))
    }

    #[test]
    fn a_stated_label_and_channel_land_in_the_view_and_in_bench_status_with_the_engineers_words() -> Result<()> {
        let label = super::StatedPlace::Label("SOUNDER_DRV at PD11".into());
        let planned = super::plan_stated_test_point(&ViewFile::default(), None, None, label, STATED.into())
            .map_err(anyhow::Error::msg)?;
        assert!(matches!(&planned, super::StatedEdit::Ask { subject, .. }
            if subject == "a test point \"SOUNDER_DRV at PD11\" that is not in the graph"));
        let (view, reply) = record(&ViewFile::default(), planned)?;
        assert_eq!(reply["created"], true);
        assert_eq!(reply["test_point"]["stated_to_agent"], STATED);
        let tip = reply["test_point"]["id"].as_str().unwrap_or_default().to_owned();
        let (view, ground) = record(&view, super::plan_stated_test_point(
            &view, None, None, super::StatedPlace::Label("J3 ground".into()), STATED.into()).map_err(anyhow::Error::msg)?)?;
        let ground = ground["test_point"]["id"].as_str().map(str::to_owned);

        let rows = super::rows(&view, None, None);
        let planned = super::plan_stated_assignment(&view, &rows, scope(), "CH1".into(), tip.clone(), ground.clone(), STATED.into())
            .map_err(anyhow::Error::msg)?;
        let super::StatedEdit::Ask { subject, op } = &planned else {
            anyhow::bail!("an assignment to ask for");
        };
        assert_eq!(
            subject,
            "that SDS3034X HD CH1 is on \"SOUNDER_DRV at PD11\" (not in the graph) with its reference on \"J3 ground\" (not in the graph)"
        );
        let mut confirmed = Confirmed::default();
        let (view, reply) = record(&view, planned.clone())?;
        confirmed.note(op, &view);
        assert_eq!(reply["assignment"]["test_point"]["id"], tip.as_str());
        assert_eq!(reply["assignment"]["reference"]["id"], json!(ground));
        assert_eq!(reply["assignment"]["stated_to_agent"], STATED);
        assert_eq!(view.remembered_instruments().next(), Some(&scope()), "the instrument is remembered as Instruments does");

        // Saved and read back, then listed by status with the engineer's words.
        let view = view_file::parse(&view_file::to_bytes(&view)?).map_err(|error| anyhow::anyhow!("{error:?}"))?;
        let rows = super::rows(&view, None, None);
        let status = super::overlay_status(&view, &rows, &confirmed, false, &|_| true, 0, 8);
        assert_eq!(status["test_points"]["total"], 2);
        assert_eq!(status["test_points"]["items"][0]["stated_to_agent"], STATED);
        let assignment = &status["assignments"]["items"][0];
        assert_eq!(assignment["channel"], "CH1");
        assert_eq!(assignment["stated_to_agent"], STATED);
        assert_eq!(assignment["confirmed"], true, "the engineer allowed it in this session");
        let tooltip = rows.iter().find(|row| row.id == tip).and_then(|row| row.stated_to_agent.clone()).unwrap_or_default();
        assert!(tooltip.contains("SDS3034X HD CH1 recorded by the agent") && tooltip.contains(STATED), "{tooltip}");

        // Asked again: answered from the view, nothing to ask.
        let again = super::plan_stated_assignment(&view, &rows, scope(), "CH1".into(), tip.clone(), ground, STATED.into())
            .map_err(anyhow::Error::msg)?;
        assert!(matches!(again, super::StatedEdit::Recorded(_)));

        // The engineer choosing the point again makes the hookup theirs.
        let chosen = view_file::apply_test_points(&view, TestPointOp::Assign {
            instrument: scope().id, channel: "CH1".into(), test_point: Some(tip), remember: None,
        }).map_err(|error| anyhow::anyhow!("{error}"))?;
        assert!(chosen.assignment(&scope().id, "CH1").is_some_and(|assignment| assignment.stated_to_agent.is_none()));
        Ok(())
    }

    #[test]
    fn a_recording_the_settings_allowed_is_saved_with_its_words_but_not_confirmed() -> Result<()> {
        let label = super::StatedPlace::Label("SOUNDER_DRV at PD11".into());
        let planned = super::plan_stated_test_point(&ViewFile::default(), None, None, label, STATED.into())
            .map_err(anyhow::Error::msg)?;
        let (view, reply) = record(&ViewFile::default(), planned)?;
        let tip = reply["test_point"]["id"].as_str().unwrap_or_default().to_owned();
        let rows = super::rows(&view, None, None);
        let planned = super::plan_stated_assignment(&view, &rows, scope(), "CH1".into(), tip, None, STATED.into())
            .map_err(anyhow::Error::msg)?;
        // No engineer answered, so nothing is noted as confirmed.
        let (view, _) = record(&view, planned)?;
        let confirmed = Confirmed::default();
        let rows = super::rows(&view, None, None);
        let status = super::overlay_status(&view, &rows, &confirmed, false, &|_| true, 0, 8);
        let assignment = &status["assignments"]["items"][0];
        assert_eq!(assignment["confirmed"], false);
        assert_eq!(assignment["stated_to_agent"], STATED);
        let tooltip = rows.iter().find_map(|row| row.stated_to_agent.clone()).unwrap_or_default();
        assert!(tooltip.contains("SDS3034X HD CH1 recorded by the agent") && tooltip.contains(STATED), "{tooltip}");
        Ok(())
    }

    #[test]
    fn an_approval_holds_only_for_the_document_and_edit_it_showed() -> Result<()> {
        let planned = || {
            super::plan_stated_test_point(
                &ViewFile::default(), None, None, super::StatedPlace::Label("TP1".into()), STATED.into(),
            )
            .map_err(anyhow::Error::msg)
        };
        let super::StatedEdit::Ask { op, .. } = planned()? else {
            anyhow::bail!("a point to ask for");
        };
        let shown = super::ShownRecording::of("document-a".into(), op);
        assert!(matches!(super::approved_edit(&shown, "document-a", planned()?), Ok(super::StatedEdit::Ask { .. })));
        // The engineer switched graphs between the question and the answer.
        assert_eq!(
            super::approved_edit(&shown, "document-b", planned()?).err().as_deref(),
            Some(super::CHANGED_WHILE_CONFIRMING)
        );
        // The same document, but the edit planned now is not the one shown.
        let other = super::plan_stated_test_point(
            &ViewFile::default(), None, None, super::StatedPlace::Label("TP2".into()), STATED.into(),
        )
        .map_err(anyhow::Error::msg)?;
        assert!(super::approved_edit(&shown, "document-a", other).is_err());
        // Nothing was shown, yet the document now needs an edit.
        assert!(super::approved_edit(&super::ShownRecording::default(), "document-a", planned()?).is_err());
        Ok(())
    }

    #[test]
    fn an_existing_point_is_returned_only_from_the_graph_it_was_checked_in() -> Result<()> {
        let (assembly, view) = hooked()?;
        let topology = super::Topology::new(&assembly);
        let place = super::StatedPlace::Graph { instance: "controller".into(), contact: "tp8".into() };
        let recorded = || {
            super::plan_stated_test_point(&view, Some(&assembly), Some(&topology), place.clone(), STATED.into())
                .map_err(anyhow::Error::msg)
        };
        assert!(matches!(recorded(), Ok(super::StatedEdit::Recorded(_))));
        let checked = super::ShownRecording::recorded_in("document-a".into());
        assert!(matches!(super::approved_edit(&checked, "document-a", recorded()?), Ok(super::StatedEdit::Recorded(_))));
        // The engineer switched to another graph that also has controller · tp8.
        assert_eq!(
            super::approved_edit(&checked, "document-b", recorded()?).err().as_deref(),
            Some(super::CHANGED_WHILE_CONFIRMING)
        );
        assert!(super::approved_edit(&super::ShownRecording::default(), "document-a", recorded()?).is_err());
        Ok(())
    }

    #[test]
    fn the_agent_never_moves_a_channel_and_refuses_what_status_does_not_list() -> Result<()> {
        let (_, view) = hooked()?;
        let rows = super::rows(&view, None, None);
        let refusal = |instrument: view_file::RememberedInstrument, channel: &str, point: &str, reference: Option<&str>| {
            super::plan_stated_assignment(&view, &rows, instrument, channel.into(), point.into(), reference.map(str::to_owned), STATED.into())
                .err()
                .unwrap_or_default()
        };
        let demo = view_file::RememberedInstrument { id: "demo.scope".into(), channels: vec!["CH1".into(), "CH2".into()], ..scope() };
        assert!(refusal(demo.clone(), "CH1", "tp-reference", None).contains("is already on \"TP8\""));
        assert!(refusal(demo.clone(), "CH3", "tp-tip", None).contains("has no channel CH3"));
        assert!(refusal(demo.clone(), "CH2", "tp-missing", None).contains("There is no test point tp-missing"));
        assert!(refusal(demo, "CH2", "tp-tip", Some("tp-gone")).contains("There is no test point tp-gone"));
        let moved = view_file::apply_test_points(&view, TestPointOp::AssignStated {
            instrument: "demo.scope".into(), channel: "CH1".into(), test_point: "tp-reference".into(),
            reference: None, remember: None, statement: STATED.into(),
        });
        assert!(matches!(moved, Err(view_file::Refusal::Assigned)), "the model refuses a move too");
        Ok(())
    }

    #[test]
    fn a_graph_place_is_named_by_instance_and_contact_and_an_existing_point_is_returned() -> Result<()> {
        let (assembly, view) = hooked()?;
        let topology = super::Topology::new(&assembly);
        let plan = |instance: &str, contact: &str, assembly: Option<&super::Assembly>| {
            let place = super::StatedPlace::Graph { instance: instance.into(), contact: contact.into() };
            super::plan_stated_test_point(&view, assembly, Some(&topology), place, STATED.into())
        };
        let existing = plan("controller", "tp8", Some(&assembly)).map_err(anyhow::Error::msg)?;
        let super::StatedEdit::Recorded(existing) = existing else {
            anyhow::bail!("the point on TP8 is returned");
        };
        assert_eq!(existing["created"], false);
        assert_eq!(existing["test_point"]["id"], "tp-tip");
        assert!(existing["test_point"]["stated_to_agent"].is_null(), "the engineer's point is left as it was");

        let planned = plan("controller", "j4-1", Some(&assembly)).map_err(anyhow::Error::msg)?;
        assert!(matches!(&planned, super::StatedEdit::Ask { subject, .. } if subject.starts_with("a test point \"J4.1\" at ")));
        let super::StatedEdit::Ask { op, .. } = planned else {
            anyhow::bail!("a new point to ask for");
        };
        let next = view_file::apply_test_points(&view, op.clone()).map_err(|error| anyhow::anyhow!("{error}"))?;
        let rows = super::rows(&next, Some(&assembly), Some(&topology));
        let reply = super::stated_reply(&view, &next, &rows, &op).ok_or_else(|| anyhow::anyhow!("no reply"))?;
        assert_eq!(reply["created"], true);
        assert_eq!(reply["test_point"]["at"], json!({"instance": "controller", "contact": "j4-1", "net": false}));
        assert_eq!(reply["test_point"]["stated_to_agent"], STATED);

        let refused = |result: Result<super::StatedEdit, String>| result.err().unwrap_or_default();
        assert!(refused(plan("controller", "j4-1", None)).starts_with("No System Graph is open"));
        assert!(refused(plan("radio", "j4-1", Some(&assembly))).contains("radio is not an occurrence"));
        assert!(refused(plan("controller", "PD11", Some(&assembly))).contains("controller has no contact PD11"));
        Ok(())
    }
}

