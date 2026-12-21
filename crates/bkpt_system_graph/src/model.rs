// SPDX-License-Identifier: GPL-3.0-or-later
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};

pub type Position = [f32; 3];

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Assembly {
    pub schema: String,
    #[serde(default)]
    pub connections: Vec<Connection>,
    pub name: String,
    pub basis: String,
    pub root: String,
    pub instances: Vec<Instance>,
    pub scenes: Vec<Scene>,
    /// Which hand edits of the links file the engine applied, when any were.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overlay: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flow_review: Option<FlowReview>,
    /// Recorded wires a hand edit disputes: left out of `connections`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disputed: Vec<serde_json::Value>,
    /// What the engine did with each entry of a draft it was asked to draw.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft: Option<DraftReport>,
    /// Some connection is a one-way flow, set when the drawing is read.
    #[serde(skip)]
    pub flows: bool,
}

/// The set of source connections the engine can accept in one engineer review.
#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct FlowReview {
    pub fingerprint: String,
    pub pending: usize,
}
#[derive(Clone, Deserialize, Serialize, PartialEq, Eq, Hash)]
#[cfg_attr(any(test, feature = "test-support"), derive(Debug))]
#[serde(deny_unknown_fields)]
pub struct Endpoint {
    pub instance: String,
    pub contact: String,
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(untagged)]
pub enum Connection {
    Documented(RecordedConnection),
    Unspecified([Endpoint; 2]),
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RecordedConnection {
    pub endpoints: [Endpoint; 2],
    pub provenance: serde_json::Value,
}
impl Connection {
    pub fn admitted(&self) -> bool {
        match self {
            Self::Unspecified(_) => true,
            Self::Documented(record) => {
                // A hand edit the agent proposed is drawn, marked Proposed,
                // so the engineer can see it before accepting it.
                let proposed = record.provenance.get("declared").is_some_and(|v| v == true)
                    && record.provenance.get("review").is_some_and(|v| v == "unreviewed");
                (proposed
                    || super::declared::unreviewed_source_flow(&record.provenance)
                    || record
                        .provenance
                        .get("review")
                        .is_none_or(|v| v == "accepted"))
                    && !record
                        .provenance
                        .get("evidence")
                        .and_then(|v| v.as_array())
                        .is_some_and(|items| {
                            items.iter().any(|citation| {
                                citation
                                    .get("source_status")
                                    .is_some_and(|v| v == "unresolved")
                            })
                        })
            }
        }
    }

    /// A one-way flow from its first end to its second, not a conductor.
    /// It joins exactly its ends and is never part of a wire net.
    pub fn directed(&self) -> bool {
        match self {
            Self::Unspecified(_) => false,
            Self::Documented(record) => {
                record.provenance.get("directed").and_then(serde_json::Value::as_bool) == Some(true)
                    || record.provenance.get("kind").and_then(serde_json::Value::as_str) == Some("functional_transfer")
            }
        }
    }

    pub fn ends(&self) -> &[Endpoint; 2] {
        match self {
            Self::Documented(record) => &record.endpoints,
            Self::Unspecified(ends) => ends,
        }
    }

    fn flag(&self, key: &str) -> bool {
        match self {
            Self::Unspecified(_) => false,
            Self::Documented(record) => flagged(&record.provenance, key),
        }
    }

    /// Design intent that does not exist yet.
    pub fn planned(&self) -> bool {
        self.flag("planned")
    }

    /// A ghost of an unsaved batch, drawn only.
    pub fn draft(&self) -> bool {
        self.flag("draft")
    }

    /// Whether it takes part in nets, flows, trace, route and test points:
    /// only what exists and is saved does.
    pub fn operational(&self) -> bool {
        !self.planned() && !self.draft()
    }

    /// The batch-local reference of a draft connection.
    pub fn reference(&self) -> Option<&str> {
        match self {
            Self::Unspecified(_) => None,
            Self::Documented(record) => record.provenance.get("ref").and_then(serde_json::Value::as_str),
        }
    }

    /// The preview of the relation's intent, when it has one.
    pub fn intent(&self) -> Option<IntentPreview> {
        match self {
            Self::Unspecified(_) => None,
            Self::Documented(record) => intent_of(&record.provenance),
        }
    }
}

fn flagged(provenance: &serde_json::Value, key: &str) -> bool {
    provenance.get(key).and_then(serde_json::Value::as_bool) == Some(true)
}

fn intent_of(provenance: &serde_json::Value) -> Option<IntentPreview> {
    serde_json::from_value(provenance.get("intent")?.clone()).ok()
}

/// The start of an element's intent as the projection carries it; `more`
/// when the full text is longer.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct IntentPreview {
    pub preview: String,
    #[serde(default)]
    pub more: bool,
}

/// An intent a draft proposes for an existing element: the occurrence it is
/// listed on, or one point or relation of it.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct DraftIntent {
    #[serde(rename = "ref")]
    pub reference: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contact: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relation: Option<String>,
    pub preview: String,
    #[serde(default)]
    pub more: bool,
}

/// The engine's report of a draft: per entry, drawn or invalid.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct DraftReport {
    pub schema: String,
    pub batch: String,
    pub revision: u32,
    #[serde(default)]
    pub drawn: usize,
    #[serde(default)]
    pub invalid: usize,
    #[serde(default)]
    pub entries: Vec<DraftEntry>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct DraftEntry {
    /// `declared_module`, `declared_contact`, `declared_relation` or `intent`.
    pub kind: String,
    #[serde(default, rename = "ref", skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
    /// The position of an entry the engine could not name by its `ref`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index: Option<usize>,
    pub status: DraftStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DraftStatus {
    Drawn,
    Invalid,
}

fn is_false(value: &bool) -> bool {
    !*value
}
#[derive(Clone, Copy, Default, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    #[default]
    Declared,
    Simulated,
    Observed,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Instrument {
    #[serde(default)]
    pub origin: Origin,
    pub id: String,
    pub label: String,
    pub channels: Vec<String>,
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Binding {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference: Option<Endpoint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance: Option<String>,
    #[serde(skip)]
    pub confirmed: bool,
    #[serde(skip)]
    pub reference_confirmed: bool,
    pub instrument: String,
    pub channel: String,
    #[serde(default)]
    pub net_only: bool,
    #[serde(rename = "anchor", alias = "tip")]
    pub tip: Endpoint,
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Instance {
    pub id: String,
    pub definition: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mount: Option<String>,
    /// Design intent that does not exist yet.
    #[serde(default, skip_serializing_if = "is_false")]
    pub planned: bool,
    /// Added by an unsaved batch, drawn as a ghost.
    #[serde(default, skip_serializing_if = "is_false")]
    pub draft: bool,
    /// The batch-local reference of a draft occurrence.
    #[serde(default, rename = "ref", skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
    /// Intents a draft proposes for this occurrence, its points or its
    /// relations.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub draft_intents: Vec<DraftIntent>,
}
impl Instance {
    /// Whether it takes part in nets, trace, route and test points.
    pub fn operational(&self) -> bool {
        !self.planned && !self.draft
    }

    /// The definition as the design names it. An occurrence with hand edits
    /// is drawn from its own copy, `<definition>#<occurrence>`, which is an
    /// internal name: everything keyed by definition uses this one.
    pub fn kind(&self) -> &str {
        base_definition(&self.definition)
    }
}

/// `controller@1` for `controller@1#root/controller`.
pub fn base_definition(definition: &str) -> &str {
    definition.split('#').next().unwrap_or(definition)
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Scene {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub basis: Option<String>,
    pub id: String,
    pub name: String,
    pub parts: Vec<Part>,
    pub links: Vec<[String; 2]>,
    pub contacts: Vec<Contact>,
    /// Presentation hints of the definition, when the design gives any.
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "lenient")]
    pub display: Option<Display>,
    /// The start of the definition's intent; a module added by hand has it
    /// on its own definition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent: Option<IntentPreview>,
}

/// How a definition asks to be drawn. Optional throughout: a hint that does
/// not parse is dropped, never an error.
#[derive(Clone, Default, Serialize)]
#[cfg_attr(any(test, feature = "test-support"), derive(Debug, PartialEq))]
pub struct Display {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// The bands of this definition's own picture, top to bottom.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stages: Vec<Stage>,
    /// Slot ID of a child to the ID of its stage.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub stage_of: BTreeMap<String, String>,
}

#[derive(Clone, Serialize)]
#[cfg_attr(any(test, feature = "test-support"), derive(Debug, PartialEq))]
pub struct Stage {
    pub id: String,
    pub label: String,
}

impl Display {
    /// The position of the stage `slot` sits in, when it names a known one.
    pub fn stage_index(&self, slot: &str) -> Option<usize> {
        let stage = self.stage_of.get(slot)?;
        self.stages.iter().position(|known| &known.id == stage)
    }
}

/// The most stages a layer is drawn with, as the design format allows.
const MOST_STAGES: usize = 16;

fn lenient<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Option<Display>, D::Error> {
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(value.as_ref().and_then(Display::read))
}

fn text(value: &serde_json::Value) -> Option<String> {
    value.as_str().filter(|text| !text.is_empty()).map(str::to_owned)
}

impl Display {
    /// Each hint is read on its own: one that does not parse is dropped and
    /// the others are kept. A stage without a label is named by its ID.
    fn read(value: &serde_json::Value) -> Option<Self> {
        let hints = value.as_object()?;
        let stages = hints
            .get("stages")
            .and_then(serde_json::Value::as_array)
            .map(|list| {
                list.iter()
                    .filter_map(|stage| {
                        let id = stage.get("id").and_then(text)?;
                        let label = stage.get("label").and_then(text).unwrap_or_else(|| id.clone());
                        Some(Stage { id, label })
                    })
                    .take(MOST_STAGES)
                    .collect()
            })
            .unwrap_or_default();
        let stage_of = hints
            .get("stage_of")
            .and_then(serde_json::Value::as_object)
            .map(|places| {
                places
                    .iter()
                    .filter_map(|(slot, stage)| Some((slot.clone(), text(stage)?)))
                    .collect()
            })
            .unwrap_or_default();
        let display = Self {
            kind: hints.get("kind").and_then(text),
            stages,
            stage_of,
        };
        (display.kind.is_some() || !display.stages.is_empty() || !display.stage_of.is_empty()).then_some(display)
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Part {
    pub id: String,
    pub label: String,
    pub shape: Shape,
    pub at: Position,
    pub size: Position,
    #[serde(default, skip_serializing_if = "is_false")]
    pub planned: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub draft: bool,
    #[serde(default, rename = "ref", skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
    /// The start of the slot's intent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent: Option<IntentPreview>,
}
#[derive(Clone, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Shape {
    Board,
    Enclosure,
    Package,
    Connector,
}
#[derive(Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ContactKind {
    #[default]
    Physical,
    Net,
}
impl ContactKind {
    fn is_physical(&self) -> bool {
        *self == Self::Physical
    }
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Contact {
    #[serde(default, skip_serializing_if = "ContactKind::is_physical")]
    pub kind: ContactKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<String>,
    pub id: String,
    pub at: Position,
    pub label: String,
    pub signal: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent: Option<IntentPreview>,
}

impl Contact {
    /// Planned or a ghost, from the provenance the engine projects.
    pub fn operational(&self) -> bool {
        self.provenance
            .as_ref()
            .is_none_or(|provenance| !flagged(provenance, "planned") && !flagged(provenance, "draft"))
    }
}

impl Assembly {
    /// The picture without the ghosts of open batches, as a saved design
    /// and links file project it: what bench evidence and placements are
    /// made against. `None` when it draws no ghost.
    pub fn without_drafts(&self) -> Option<Self> {
        let draft_contact = |contact: &Contact| contact.provenance.as_ref().is_some_and(|provenance| flagged(provenance, "draft"));
        let any = self.draft.is_some()
            || self.instances.iter().any(|instance| instance.draft || !instance.draft_intents.is_empty())
            || self.connections.iter().any(Connection::draft)
            || self.scenes.iter().any(|scene| scene.parts.iter().any(|part| part.draft) || scene.contacts.iter().any(draft_contact));
        if !any {
            return None;
        }
        let mut kept = self.clone();
        kept.draft = None;
        kept.instances.retain(|instance| !instance.draft);
        for instance in &mut kept.instances {
            instance.draft_intents.clear();
        }
        let used: HashSet<String> = kept.instances.iter().map(|instance| instance.definition.clone()).collect();
        let ghosts: HashSet<&str> = self.instances.iter().filter(|instance| instance.draft).map(|instance| instance.definition.as_str()).collect();
        kept.scenes.retain(|scene| !ghosts.contains(scene.id.as_str()) || used.contains(&scene.id));
        for scene in &mut kept.scenes {
            scene.parts.retain(|part| !part.draft);
            scene.contacts.retain(|contact| !draft_contact(contact));
        }
        kept.connections.retain(|connection| !connection.draft());
        kept.flows = kept.connections.iter().any(Connection::directed);
        Some(kept)
    }

    pub fn parse(bytes: &[u8]) -> Result<Self> {
        ensure!(bytes.len() <= 1024 * 1024, "Assembly exceeds 1 MiB");
        let mut value: Self = serde_json::from_slice(bytes)?;
        value.flows = value.connections.iter().any(Connection::directed);
        ensure!(
            value.schema == "bkpt.system-assembly.v1",
            "Unsupported system assembly schema"
        );
        let ids: HashSet<_> = value.scenes.iter().map(|s| &s.id).collect();
        ensure!(
            (1..=256).contains(&value.scenes.len()),
            "An assembly must have 1 to 256 layer definitions (found {})",
            value.scenes.len()
        );
        ensure!(
            (1..=512).contains(&value.instances.len()),
            "An assembly must have 1 to 512 layer instances (found {})",
            value.instances.len()
        );
        ensure!(ids.len() == value.scenes.len(), "Repeated layer definition ID");
        let finite = |at: &Position| at.iter().all(|v| v.is_finite() && v.abs() <= 10000.);
        for scene in &value.scenes {
            ensure!(
                scene.parts.len() <= 128
                    && scene.contacts.len() <= 512
                    && scene.links.len() <= 512,
                "Scene exceeds rendering bounds"
            );
            let part_ids: HashSet<_> = scene.parts.iter().map(|p| &p.id).collect();
            let contact_ids: HashSet<_> = scene.contacts.iter().map(|p| &p.id).collect();
            ensure!(
                part_ids.len() == scene.parts.len() && contact_ids.len() == scene.contacts.len(),
                "Repeated scene member"
            );
            for p in &scene.parts {
                ensure!(
                    finite(&p.at) && finite(&p.size) && p.size.iter().all(|v| *v > 0.),
                    "Invalid part geometry or child scene"
                );
            }
            ensure!(
                scene.contacts.iter().all(|p| finite(&p.at))
                    && scene.links.iter().flatten().all(|id| part_ids.contains(id)),
                "Invalid endpoint or link"
            );
        }
        let parents: HashMap<_, _> = value
            .instances
            .iter()
            .map(|i| (i.id.as_str(), i.parent.as_deref()))
            .collect();
        let mut connected = HashSet::from([value.root.as_str()]);
        let instances: HashSet<_> = value.instances.iter().map(|i| &i.id).collect();
        ensure!(
            instances.len() == value.instances.len() && instances.contains(&value.root),
            "Duplicate or missing root instance"
        );
        let mut mounts = HashSet::new();
        for i in &value.instances {
            ensure!(
                ids.contains(&i.definition),
                "Missing graph definition for {}",
                i.id
            );
            ensure!(
                i.parent.is_none() == (i.id == value.root),
                "Assembly must have one root"
            );
            let mut pending = HashSet::new();
            let mut next = i.id.as_str();
            while !connected.contains(next) {
                ensure!(pending.insert(next), "Cyclic assembly");
                next = parents
                    .get(next)
                    .copied()
                    .flatten()
                    .ok_or_else(|| anyhow::anyhow!("Disconnected instance"))?;
            }
            connected.extend(pending);
            if let Some(mount) = &i.mount {
                let parent = i.parent.as_ref().and_then(|p| value.scene(p));
                ensure!(
                    parent.is_some_and(|p| p.parts.iter().any(|part| &part.id == mount))
                        && mounts.insert((&i.parent, mount)),
                    "Unknown or occupied assembly mount"
                );
            }
        }
        let valid = |ep: &Endpoint| {
            value
                .scene(&ep.instance)
                .is_some_and(|s| s.contacts.iter().any(|c| c.id == ep.contact))
        };
        ensure!(
            value.connections.iter().all(|edge| {
                let [a, b] = edge.ends();
                a != b && valid(a) && valid(b)
            }),
            "Invalid physical connection"
        );
        ensure!(value.connections.len() <= 8192, "Assembly exceeds wiring bounds");
        Ok(value)
    }
    pub fn scene(&self, id: &str) -> Option<&Scene> {
        let instance = self.instances.iter().find(|i| i.id == id)?;
        self.scenes.iter().find(|s| s.id == instance.definition)
    }

    /// Whether a contact exists and is saved, so a test point or a lead may
    /// sit on it: not on a planned or ghost occurrence, not a planned or
    /// ghost point.
    pub fn operational_contact(&self, endpoint: &Endpoint) -> bool {
        self.instances
            .iter()
            .find(|instance| instance.id == endpoint.instance)
            .is_some_and(Instance::operational)
            && self
                .scene(&endpoint.instance)
                .and_then(|scene| scene.contacts.iter().find(|contact| contact.id == endpoint.contact))
                .is_some_and(Contact::operational)
    }
    /// Every contact a recorded wire chain reaches from `start`.
    #[cfg(any(test, feature = "test-support"))]
    pub fn reachable<'a>(&'a self, start: &Endpoint) -> Vec<&'a Endpoint> {
        let mut neighbors: HashMap<&Endpoint, Vec<&Endpoint>> = HashMap::new();
        for edge in self.connections.iter().filter(|edge| edge.admitted() && edge.operational()) {
            let [a, b] = edge.ends();
            neighbors.entry(a).or_default().push(b);
            neighbors.entry(b).or_default().push(a);
        }
        let mut seen = HashSet::new();
        let mut pending = neighbors.get(start).cloned().unwrap_or_default();
        let mut found = Vec::new();
        while let Some(endpoint) = pending.pop() {
            if endpoint == start || !seen.insert(endpoint) {
                continue;
            }
            found.push(endpoint);
            if let Some(more) = neighbors.get(endpoint) {
                pending.extend(more)
            }
        }
        found
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use anyhow::Result;
    use serde_json::json;

    #[test]
    fn the_picture_without_ghosts_is_what_the_saved_files_draw() -> Result<()> {
        let contact = |id: &str, provenance: serde_json::Value| json!({"id": id, "label": id, "signal": "", "at": [0.0, 0.0, 0.0], "provenance": provenance});
        let part = |id: &str, extra: serde_json::Value| {
            let mut part = json!({"id": id, "label": id, "shape": "enclosure", "at": [0.0, 0.0, 0.0], "size": [1.0, 1.0, 1.0]});
            if let (Some(part), Some(extra)) = (part.as_object_mut(), extra.as_object()) {
                part.extend(extra.clone());
            }
            part
        };
        let saved = json!({"schema": "bkpt.system-assembly.v1", "name": "Pump", "basis": "test", "root": "root",
            "instances": [{"id": "root", "definition": "root@1#root"}, {"id": "root/pump", "definition": "declared.m-pump@1", "parent": "root", "mount": "pump", "planned": true}],
            "scenes": [
                {"id": "root@1#root", "name": "Pump", "links": [], "contacts": [], "parts": [part("pump", json!({"planned": true}))]},
                {"id": "declared.m-pump@1", "name": "Pump", "links": [], "parts": [], "contacts": [contact("out", json!({"declared": true, "planned": true}))]}
            ],
            "connections": []});
        let mut drawn = saved.clone();
        drawn["instances"].as_array_mut().into_iter().for_each(|instances| {
            instances.push(json!({"id": "root/horn", "definition": "declared.horn@1", "parent": "root", "mount": "horn", "draft": true, "ref": "horn"}));
            instances[0]["draft_intents"] = json!([{"ref": "says", "preview": "A pump.", "more": false}]);
        });
        drawn["scenes"][0]["parts"].as_array_mut().into_iter().for_each(|parts| parts.push(part("horn", json!({"draft": true, "ref": "horn"}))));
        drawn["scenes"][1]["contacts"].as_array_mut().into_iter().for_each(|contacts| contacts.push(contact("spare", json!({"declared": true, "draft": true, "ref": "spare"}))));
        drawn["scenes"].as_array_mut().into_iter().for_each(|scenes| {
            scenes.push(json!({"id": "declared.horn@1", "name": "Horn", "links": [], "parts": [], "contacts": [contact("in", json!({"declared": true, "draft": true, "ref": "horn-in"}))]}))
        });
        drawn["connections"] = json!([{"endpoints": [{"instance": "root/pump", "contact": "out"}, {"instance": "root/horn", "contact": "in"}],
            "provenance": {"declared": true, "draft": true, "ref": "w", "kind": "continuity", "occurrence": "root", "relation": "w"}}]);
        let drawn = Assembly::parse(&serde_json::to_vec(&drawn)?)?;
        let saved = Assembly::parse(&serde_json::to_vec(&saved)?)?;
        let stripped = drawn.without_drafts().ok_or_else(|| anyhow::anyhow!("ghosts are drawn"))?;
        assert_eq!(serde_json::to_value(&stripped)?, serde_json::to_value(&saved)?, "the same as the picture of the saved files");
        assert!(saved.without_drafts().is_none(), "nothing to strip");
        Ok(())
    }

    /// The engine's projection of a stub design with a links v2 file (a
    /// module with intent, a planned module, a wire with intent) and a
    /// draft (a planned module, a flow, an intent for a point and one for
    /// a relation that does not exist).
    pub(crate) const EDIT_MODE_PROJECTION: &str = r#"{"basis":"As designed, accepted continuity and signal flow, generated layout","connections":[{"endpoints":[{"contact":"x","instance":"root/a"},{"contact":"y","instance":"root/a"}],"provenance":{"basis":"Declared continuity","condition":null,"conflict":null,"declared":true,"directed":false,"evidence":["engineer | Studio"],"evidence_id":"sidecar:ev-1","intent":{"more":false,"preview":"Joins x and y."},"kind":"continuity","occurrence":"root/a","origin":"declaration","relation":"r-1","review":"accepted","state":null}},{"endpoints":[{"contact":"z","instance":"root/a/c"},{"contact":"y","instance":"root/a"}],"provenance":{"basis":"Declared signal flow","condition":null,"conflict":null,"declared":true,"directed":true,"draft":true,"evidence":["draft | batch b1 revision 3"],"evidence_id":"sidecar:draft:","kind":"functional_transfer","occurrence":"root/a","origin":"declaration","planned":true,"ref":"w","relation":"r-2","review":"unreviewed","state":null}}],"disputed":[],"draft":{"batch":"b1","drawn":3,"entries":[{"kind":"declared_module","ref":"m","status":"drawn"},{"kind":"declared_relation","ref":"w","status":"drawn"},{"kind":"intent","ref":"i1","status":"drawn"},{"error":"root owns no relation r-9","kind":"intent","ref":"i4","status":"invalid"}],"invalid":1,"revision":3,"schema":"bkpt.system-draft.v1"},"instances":[{"definition":"root@1#root","id":"root","mount":null,"parent":null},{"definition":"declared.m-a@1#root/a","draft_intents":[{"contact":"y","more":false,"preview":"Reads the level.","ref":"i1"}],"id":"root/a","mount":"a","parent":"root"},{"definition":"declared.m-b@1","id":"root/a/b","mount":"b","parent":"root/a","planned":true},{"definition":"declared.m-c@1","draft":true,"id":"root/a/c","mount":"c","parent":"root/a","planned":true,"ref":"m"}],"name":"Pump","overlay":{"contacts":1,"disputes":0,"invalid_total":0,"modules":2,"relations":1,"snapshot":"de64914abf6d8273e0055393b814931a9c226cfb1725f209e84d2a6cbe125b67","state":"applied","withheld":{"disputed":0,"unreviewed":0}},"root":"root","scenes":[{"basis":"Generated logical layout","contacts":[],"id":"root@1","links":[],"name":"Pump","parts":[]},{"basis":"Generated logical layout","contacts":[],"id":"root@1#root","links":[],"name":"Pump","parts":[{"at":[0.0,0.0,0.0],"id":"a","label":"A","shape":"enclosure","size":[1.5,0.6,1.2]}]},{"basis":"Generated logical layout","contacts":[{"at":[0.0,0.0,0.6],"evidence":[],"id":"x","intent":{"more":false,"preview":"Carries the clock."},"kind":"net","label":"X","provenance":{"declared":true,"occurrence":"root/a","origin":"declaration","review":"accepted"},"signal":""}],"id":"declared.m-a@1","intent":{"more":false,"preview":"Holds the logic."},"links":[],"name":"A","parts":[],"provenance":{"declared":true,"occurrence":"root/a","origin":"declaration","review":"accepted"}},{"basis":"Generated logical layout","contacts":[{"at":[-1.0,0.0,0.6],"evidence":[],"id":"x","intent":{"more":false,"preview":"Carries the clock."},"kind":"net","label":"X","provenance":{"declared":true,"occurrence":"root/a","origin":"declaration","review":"accepted"},"signal":""},{"at":[1.0,0.0,0.6],"id":"y","kind":"net","label":"Y","provenance":{"declared":true,"occurrence":"root/a","origin":"declaration","review":"accepted"},"signal":""}],"id":"declared.m-a@1#root/a","intent":{"more":false,"preview":"Holds the logic."},"links":[],"name":"A","parts":[{"at":[-1.0,0.0,0.0],"id":"b","label":"B","planned":true,"shape":"enclosure","size":[1.5,0.6,1.2]},{"at":[1.0,0.0,0.0],"draft":true,"id":"c","label":"C","planned":true,"ref":"m","shape":"enclosure","size":[1.5,0.6,1.2]}],"provenance":{"declared":true,"occurrence":"root/a","origin":"declaration","review":"accepted"}},{"basis":"Generated logical layout","contacts":[],"id":"declared.m-b@1","links":[],"name":"B","parts":[],"provenance":{"declared":true,"occurrence":"root/a/b","origin":"declaration","planned":true,"review":"accepted"}},{"basis":"Generated logical layout","contacts":[{"at":[0.0,0.0,0.6],"evidence":[],"id":"z","kind":"net","label":"Z","provenance":{"declared":true,"draft":true,"occurrence":"root/a/c","origin":"declaration","planned":true,"ref":"m","review":"unreviewed"},"signal":""}],"id":"declared.m-c@1","intent":{"more":false,"preview":"Measures the level."},"links":[],"name":"C","parts":[],"provenance":{"declared":true,"draft":true,"occurrence":"root/a/c","origin":"declaration","planned":true,"ref":"m","review":"unreviewed"}}],"schema":"bkpt.system-assembly.v1"}"#;

    #[test]
    fn a_projection_without_edit_mode_fields_reads_and_writes_as_before() -> Result<()> {
        let written = json!({
            "schema": "bkpt.system-assembly.v1", "connections": [
                {"endpoints": [{"instance": "root/a", "contact": "x"}, {"instance": "root", "contact": "p"}],
                 "provenance": {"declared": true, "review": "accepted", "kind": "continuity"}}],
            "name": "Plain", "basis": "test", "root": "root",
            "instances": [{"id": "root", "definition": "top"}, {"id": "root/a", "definition": "box", "parent": "root", "mount": "a"}],
            "scenes": [
                {"id": "top", "name": "Top", "parts": [{"id": "a", "label": "A", "shape": "board", "at": [0.0, 0.0, 0.0], "size": [1.0, 1.0, 1.0]}],
                 "links": [], "contacts": [{"id": "p", "at": [0.0, 0.0, 0.0], "label": "P", "signal": ""}]},
                {"id": "box", "name": "Box", "parts": [], "links": [], "contacts": [{"kind": "net", "id": "x", "at": [0.0, 0.0, 0.0], "label": "X", "signal": ""}]}
            ]
        });
        let assembly = Assembly::parse(&serde_json::to_vec(&written)?)?;
        assert!(assembly.draft.is_none());
        assert!(assembly.instances.iter().all(|instance| instance.operational() && instance.draft_intents.is_empty()));
        assert!(assembly.connections.iter().all(Connection::operational));
        assert_eq!(serde_json::to_value(&assembly)?, written, "nothing new is written for an assembly without edit mode");
        Ok(())
    }

    #[test]
    fn planned_draft_and_intent_fields_are_read_where_the_engine_puts_them() -> Result<()> {
        let assembly = Assembly::parse(EDIT_MODE_PROJECTION.as_bytes())?;
        let instance = |id: &str| assembly.instances.iter().find(|instance| instance.id == id);
        let ghost = instance("root/a/c").ok_or_else(|| anyhow::anyhow!("no ghost"))?;
        assert!(ghost.planned && ghost.draft && ghost.reference.as_deref() == Some("m"));
        let planned = instance("root/a/b").ok_or_else(|| anyhow::anyhow!("no planned module"))?;
        assert!(planned.planned && !planned.draft && !planned.operational());
        let proposed = &instance("root/a").ok_or_else(|| anyhow::anyhow!("no module"))?.draft_intents;
        assert_eq!((proposed[0].reference.as_str(), proposed[0].contact.as_deref(), proposed[0].preview.as_str()), ("i1", Some("y"), "Reads the level."));
        let scene = assembly.scene("root/a").ok_or_else(|| anyhow::anyhow!("no scene"))?;
        assert_eq!(scene.intent.as_ref().map(|intent| intent.preview.as_str()), Some("Holds the logic."));
        assert_eq!(scene.contacts[0].intent.as_ref().map(|intent| intent.preview.as_str()), Some("Carries the clock."));
        let part = scene.parts.iter().find(|part| part.id == "c").ok_or_else(|| anyhow::anyhow!("no part"))?;
        assert!(part.draft && part.planned && part.reference.as_deref() == Some("m"));
        let [wire, flow] = [&assembly.connections[0], &assembly.connections[1]];
        assert!(wire.operational() && wire.intent().is_some_and(|intent| intent.preview == "Joins x and y." && !intent.more));
        assert!(flow.draft() && flow.planned() && !flow.operational() && flow.reference() == Some("w"));
        let report = assembly.draft.as_ref().ok_or_else(|| anyhow::anyhow!("no draft report"))?;
        assert_eq!((report.batch.as_str(), report.revision, report.drawn, report.invalid), ("b1", 3, 3, 1));
        assert_eq!(report.entries[3].error.as_deref(), Some("root owns no relation r-9"));
        assert!(assembly.operational_contact(&Endpoint { instance: "root/a".into(), contact: "x".into() }));
        assert!(!assembly.operational_contact(&Endpoint { instance: "root/a/c".into(), contact: "z".into() }));
        Ok(())
    }
}