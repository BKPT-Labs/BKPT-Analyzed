// SPDX-License-Identifier: GPL-3.0-or-later
use super::bench;
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};

pub(super) type Position = [f32; 3];

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Assembly {
    pub(super) schema: String,
    #[serde(default)]
    pub(super) connections: Vec<Connection>,
    pub(super) name: String,
    pub(super) basis: String,
    pub(super) root: String,
    pub(super) instances: Vec<Instance>,
    pub(super) scenes: Vec<Scene>,
    /// Which hand edits of the links file the engine applied, when any were.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) overlay: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) flow_review: Option<FlowReview>,
    /// Recorded wires a hand edit disputes: left out of `connections`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) disputed: Vec<serde_json::Value>,
    /// Some connection is a one-way flow, set when the drawing is read.
    #[serde(skip)]
    pub(super) flows: bool,
}

/// The set of source connections the engine can accept in one engineer review.
#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
pub(super) struct FlowReview {
    pub(super) fingerprint: String,
    pub(super) pending: usize,
}
#[derive(Clone, Deserialize, Serialize, PartialEq, Eq, Hash)]
#[cfg_attr(test, derive(Debug))]
#[serde(deny_unknown_fields)]
pub(super) struct Endpoint {
    pub(super) instance: String,
    pub(super) contact: String,
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(untagged)]
pub(super) enum Connection {
    Documented(RecordedConnection),
    Unspecified([Endpoint; 2]),
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RecordedConnection {
    pub(super) endpoints: [Endpoint; 2],
    pub(super) provenance: serde_json::Value,
}
impl Connection {
    pub(super) fn admitted(&self) -> bool {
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
    pub(super) fn directed(&self) -> bool {
        match self {
            Self::Unspecified(_) => false,
            Self::Documented(record) => {
                record.provenance.get("directed").and_then(serde_json::Value::as_bool) == Some(true)
                    || record.provenance.get("kind").and_then(serde_json::Value::as_str) == Some("functional_transfer")
            }
        }
    }

    pub(super) fn ends(&self) -> &[Endpoint; 2] {
        match self {
            Self::Documented(record) => &record.endpoints,
            Self::Unspecified(ends) => ends,
        }
    }
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Instrument {
    #[serde(default)]
    pub(super) origin: bench::Origin,
    pub(super) id: String,
    pub(super) label: String,
    pub(super) channels: Vec<String>,
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Binding {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) reference: Option<Endpoint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) provenance: Option<String>,
    #[serde(skip)]
    pub(super) confirmed: bool,
    #[serde(skip)]
    pub(super) reference_confirmed: bool,
    pub(super) instrument: String,
    pub(super) channel: String,
    #[serde(default)]
    pub(super) net_only: bool,
    #[serde(rename = "anchor", alias = "tip")]
    pub(super) tip: Endpoint,
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Instance {
    pub(super) id: String,
    pub(super) definition: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) parent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) mount: Option<String>,
}
impl Instance {
    /// The definition as the design names it. An occurrence with hand edits
    /// is drawn from its own copy, `<definition>#<occurrence>`, which is an
    /// internal name: everything keyed by definition uses this one.
    pub(super) fn kind(&self) -> &str {
        base_definition(&self.definition)
    }
}

/// `controller@1` for `controller@1#root/controller`.
pub(super) fn base_definition(definition: &str) -> &str {
    definition.split('#').next().unwrap_or(definition)
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Scene {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) provenance: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) basis: Option<String>,
    pub(super) id: String,
    pub(super) name: String,
    pub(super) parts: Vec<Part>,
    pub(super) links: Vec<[String; 2]>,
    pub(super) contacts: Vec<Contact>,
    /// Presentation hints of the definition, when the design gives any.
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "lenient")]
    pub(super) display: Option<Display>,
}

/// How a definition asks to be drawn. Optional throughout: a hint that does
/// not parse is dropped, never an error.
#[derive(Clone, Default, Serialize)]
#[cfg_attr(test, derive(Debug, PartialEq))]
pub(super) struct Display {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) kind: Option<String>,
    /// The bands of this definition's own picture, top to bottom.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) stages: Vec<Stage>,
    /// Slot ID of a child to the ID of its stage.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) stage_of: BTreeMap<String, String>,
}

#[derive(Clone, Serialize)]
#[cfg_attr(test, derive(Debug, PartialEq))]
pub(super) struct Stage {
    pub(super) id: String,
    pub(super) label: String,
}

impl Display {
    /// The position of the stage `slot` sits in, when it names a known one.
    pub(super) fn stage_index(&self, slot: &str) -> Option<usize> {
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
pub(super) struct Part {
    pub(super) id: String,
    pub(super) label: String,
    pub(super) shape: Shape,
    pub(super) at: Position,
    pub(super) size: Position,
}
#[derive(Clone, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Shape {
    Board,
    Enclosure,
    Package,
    Connector,
}
#[derive(Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum ContactKind {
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
pub(super) struct Contact {
    #[serde(default, skip_serializing_if = "ContactKind::is_physical")]
    pub(super) kind: ContactKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) provenance: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) evidence: Vec<String>,
    pub(super) id: String,
    pub(super) at: Position,
    pub(super) label: String,
    pub(super) signal: String,
}

impl Assembly {
    pub(super) fn parse(bytes: &[u8]) -> Result<Self> {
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
    pub(super) fn scene(&self, id: &str) -> Option<&Scene> {
        let instance = self.instances.iter().find(|i| i.id == id)?;
        self.scenes.iter().find(|s| s.id == instance.definition)
    }
    /// Every contact a recorded wire chain reaches from `start`.
    #[cfg(test)]
    pub(super) fn reachable<'a>(&'a self, start: &Endpoint) -> Vec<&'a Endpoint> {
        let mut neighbors: HashMap<&Endpoint, Vec<&Endpoint>> = HashMap::new();
        for edge in self.connections.iter().filter(|edge| edge.admitted()) {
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
