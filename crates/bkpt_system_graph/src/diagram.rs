// SPDX-License-Identifier: GPL-3.0-or-later
//! Flow and state diagrams of a module. The agent reads them from the source,
//! so every state and every transition names the line it was read from.

use super::{
    declared::plain_id,
    links_file::{checked_path, plain_label},
    sidecar,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use std::collections::{BTreeSet, HashMap, HashSet};

/// The most one diagram holds, so that it can still be read as one picture.
pub const MAX_NODES: usize = 64;
pub const MAX_EDGES: usize = 128;

// A diagram and its parts take no unknown field: drawn without it, one could
// say something else than a newer Studio wrote. The whole diagram is then kept
// as it is and not drawn.

/// A diagram as the view file keeps it.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Diagram {
    pub id: String,
    pub kind: Kind,
    pub label: String,
    /// The occurrence it belongs to.
    pub subject: String,
    pub nodes: Vec<Node>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub edges: Vec<Edge>,
    /// The files it names, as they were when it was kept or last checked.
    pub sources: Vec<SourceFile>,
    /// The conversation that drew it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub by: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub why: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Flow,
    State,
}

impl Kind {
    /// What it calls a node and an edge.
    pub fn words(self) -> (&'static str, &'static str) {
        match self {
            Self::Flow => ("step", "arrow"),
            Self::State => ("state", "transition"),
        }
    }

    pub fn roles(self) -> &'static [&'static str] {
        match self {
            Self::Flow => &["start", "end", "decision"],
            Self::State => &["initial", "final", "choice"],
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Node {
    pub id: String,
    pub label: String,
    /// One of `Kind::roles`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    pub at: Anchor,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Edge {
    pub id: String,
    pub from: String,
    pub to: String,
    /// What it waits for. An arrow that is always followed has none.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub label: String,
    pub at: Anchor,
}

/// Where in the source it says so.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Anchor {
    /// Relative to the project folder, as the links file writes it.
    pub path: String,
    /// Counted from 1.
    pub line: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbol: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SourceFile {
    pub path: String,
    pub sha256: String,
}

/// A file that a diagram names, as it is on disk now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reading {
    pub sha256: String,
    pub lines: u32,
}

impl Reading {
    pub fn of(mut file: impl std::io::Read) -> std::io::Result<Self> {
        let mut hasher = Sha256::new();
        let mut buffer = vec![0u8; 64 * 1024];
        let (mut lines, mut open) = (0u32, false);
        loop {
            let read = file.read(&mut buffer)?;
            let bytes = buffer.get(..read).unwrap_or_default();
            let Some(last) = bytes.last() else { break };
            hasher.update(bytes);
            let ended = bytes.iter().filter(|byte| **byte == b'\n').count();
            lines = lines.saturating_add(u32::try_from(ended).unwrap_or(u32::MAX));
            open = *last != b'\n';
        }
        Ok(Self { sha256: format!("{:x}", hasher.finalize()), lines: lines.saturating_add(u32::from(open)) })
    }
}

/// Files by their path, or in words why one cannot be read.
pub type Files = HashMap<String, Result<Reading, String>>;

/// The files that `nodes` and `edges` are in, each once.
pub fn files<'a>(nodes: &'a [Node], edges: &'a [Edge]) -> BTreeSet<&'a str> {
    nodes.iter().map(|node| &node.at).chain(edges.iter().map(|edge| &edge.at)).map(|at| at.path.as_str()).collect()
}

/// Whether a diagram can be drawn and kept. The error says what to change.
pub fn check(diagram: &Diagram) -> Result<(), String> {
    checked_id("", &diagram.id)?;
    checked_text("", "subject", &diagram.subject)?;
    checked_text("", "label", &diagram.label)?;
    for (name, text) in [("by", &diagram.by), ("why", &diagram.why)] {
        if !text.is_empty() {
            checked_text("", name, text)?;
        }
    }
    check_drawing(diagram.kind, &diagram.nodes, &diagram.edges)?;
    let named = files(&diagram.nodes, &diagram.edges);
    let mut listed: HashSet<&str> = HashSet::new();
    for source in &diagram.sources {
        let path = source.path.as_str();
        if !named.contains(path) {
            return Err(format!("sources has {path:?}, which nothing in the diagram is in"));
        }
        if !listed.insert(path) {
            return Err(format!("sources has {path} twice"));
        }
        if !sidecar::is_digest(&source.sha256) {
            return Err(format!("sources needs the SHA-256 digest of {path}, 64 hexadecimal digits"));
        }
    }
    match named.into_iter().find(|path| !listed.contains(path)) {
        Some(path) => Err(format!("sources does not have {path}")),
        None => Ok(()),
    }
}

/// The part of `check` that needs neither the files nor the module.
pub fn check_drawing(kind: Kind, nodes: &[Node], edges: &[Edge]) -> Result<(), String> {
    let (state, transition) = kind.words();
    if nodes.is_empty() {
        return Err(format!("a diagram needs at least one {state}"));
    }
    for (word, count, most) in [(state, nodes.len(), MAX_NODES), (transition, edges.len(), MAX_EDGES)] {
        if count > most {
            return Err(format!("a diagram holds at most {most} {word}s, and this one has {count}"));
        }
    }
    let mut states: HashSet<&str> = HashSet::new();
    for node in nodes {
        let named = format!("{state} {:?}: ", node.id);
        checked_id(&named, &node.id)?;
        if !states.insert(&node.id) {
            return Err(format!("two {state}s have the id {}", node.id));
        }
        checked_text(&named, "label", &node.label)?;
        if let Some(role) = &node.role
            && !kind.roles().contains(&role.as_str())
        {
            return Err(format!("{named}role must be one of {}, or left out", kind.roles().join(", ")));
        }
        checked_anchor(&named, &node.at)?;
    }
    let mut transitions: HashSet<&str> = HashSet::new();
    for edge in edges {
        let named = format!("{transition} {:?}: ", edge.id);
        checked_id(&named, &edge.id)?;
        if !transitions.insert(&edge.id) {
            return Err(format!("two {transition}s have the id {}", edge.id));
        }
        for (end, id) in [("from", &edge.from), ("to", &edge.to)] {
            if !states.contains(id.as_str()) {
                return Err(format!("{named}{end} names {id:?}, which is no {state} of the diagram"));
            }
        }
        if !edge.label.is_empty() {
            checked_text(&named, "label", &edge.label)?;
        }
        checked_anchor(&named, &edge.at)?;
    }
    Ok(())
}

/// `named` is what the text belongs to with a colon after it, or nothing for
/// the diagram itself.
fn checked_id(named: &str, id: &str) -> Result<(), String> {
    if plain_id(id) { Ok(()) } else { Err(format!("{named}id must be 1 to 128 letters, digits, '.', '_' or '-'")) }
}

fn checked_text(named: &str, what: &str, text: &str) -> Result<(), String> {
    if plain_label(text) { Ok(()) } else { Err(format!("{named}{what} must be plain text on one line, 1 to 512 bytes")) }
}

/// Whether everything is at a line its file has. `lines` knows how many there
/// are, and nothing is said of a file it does not know.
pub fn check_lines(kind: Kind, nodes: &[Node], edges: &[Edge], lines: impl Fn(&str) -> Option<u32>) -> Result<(), String> {
    let (state, transition) = kind.words();
    let nodes = nodes.iter().map(|node| (state, &node.id, &node.at));
    for (word, id, at) in nodes.chain(edges.iter().map(|edge| (transition, &edge.id, &edge.at))) {
        if let Some(lines) = lines(&at.path).filter(|lines| at.line > *lines) {
            return Err(format!("{word} {id} is at line {} of {}, and that file ends at line {lines}", at.line, at.path));
        }
    }
    Ok(())
}

fn checked_anchor(named: &str, at: &Anchor) -> Result<(), String> {
    checked_path(&at.path).map_err(|refusal| format!("{named}{refusal}"))?;
    if at.line == 0 {
        return Err(format!("{named}lines are counted from 1"));
    }
    match &at.symbol {
        Some(symbol) => checked_text(named, "symbol", symbol),
        None => Ok(()),
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use anyhow::Result;
    use serde_json::{Value, json};

    /// Two states of a charger in two files, with a way there and back.
    pub fn charging() -> Value {
        json!({
            "id": "charging", "kind": "state", "label": "Charging", "subject": "root/controller",
            "nodes": [
                {"id": "idle", "label": "Idle", "role": "initial", "at": {"path": "src/charge.c", "line": 3}},
                {"id": "fault", "label": "Fault", "at": {"path": "src/fault.c", "line": 1, "symbol": "fault_enter"}}
            ],
            "edges": [
                {"id": "trip", "from": "idle", "to": "fault", "label": "over current", "at": {"path": "src/charge.c", "line": 7}},
                {"id": "clear", "from": "fault", "to": "idle", "at": {"path": "src/fault.c", "line": 2}}
            ],
            "sources": [
                {"path": "src/charge.c", "sha256": "a".repeat(64)},
                {"path": "src/fault.c", "sha256": "b".repeat(64)}
            ],
            "by": "thread-1", "why": "How charging stops"
        })
    }

    pub fn diagram(value: Value) -> Result<Diagram> {
        Ok(serde_json::from_value(value)?)
    }

    /// Why the example is refused with `change` made to it.
    fn refused(change: impl Fn(&mut Value)) -> Result<String> {
        let mut value = charging();
        change(&mut value);
        Ok(check(&diagram(value)?).err().unwrap_or_default())
    }

    #[test]
    fn circles_loops_and_more_than_one_way_between_two_states_are_a_diagram() -> Result<()> {
        assert_eq!(check(&diagram(charging())?), Ok(()));
        assert_eq!(
            refused(|value| {
                if let Some(edges) = value["edges"].as_array_mut() {
                    edges.push(json!({"id": "retry", "from": "idle", "to": "idle", "label": "retry", "at": {"path": "src/charge.c", "line": 9}}));
                    edges.push(json!({"id": "trip-2", "from": "idle", "to": "fault", "label": "over heat", "at": {"path": "src/charge.c", "line": 8}}));
                    // A transition can have the id of a state.
                    edges.push(json!({"id": "idle", "from": "idle", "to": "fault", "at": {"path": "src/charge.c", "line": 8}}));
                }
            })?,
            ""
        );
        Ok(())
    }

    #[test]
    fn a_diagram_that_cannot_be_drawn_says_what_to_change() -> Result<()> {
        let long = "x".repeat(513);
        let cases: [(&dyn Fn(&mut Value), &str); 21] = [
            (&|value| value["id"] = json!("a b"), "id must be"),
            (&|value| value["label"] = json!(" "), "label must be plain text"),
            (&|value| value["label"] = json!(long), "label must be plain text"),
            (&|value| value["subject"] = json!("root\nroot/panel"), "subject must be plain text"),
            (&|value| value["why"] = json!("a\u{202E}b"), "why must be plain text"),
            (&|value| value["nodes"] = json!([]), "a diagram needs at least one state"),
            (&|value| value["nodes"][1]["id"] = json!("idle"), "two states have the id idle"),
            (&|value| value["nodes"][0]["id"] = json!(""), "state \"\": id must be"),
            (&|value| value["nodes"][0]["label"] = json!("one\ntwo"), "state \"idle\": label must be plain text"),
            (&|value| value["nodes"][0]["at"]["line"] = json!(0), "state \"idle\": lines are counted from 1"),
            (&|value| value["nodes"][0]["at"]["path"] = json!("../charge.c"), "state \"idle\": path must not contain . or .. segments"),
            (&|value| value["nodes"][0]["at"]["path"] = json!("C:/charge.c"), "state \"idle\": path must be relative to the project folder"),
            (&|value| value["nodes"][0]["at"]["symbol"] = json!(""), "state \"idle\": symbol must be plain text"),
            (&|value| value["edges"][1]["id"] = json!("trip"), "two transitions have the id trip"),
            (&|value| value["edges"][0]["to"] = json!("done"), "transition \"trip\": to names \"done\", which is no state of the diagram"),
            (&|value| value["edges"][0]["from"] = json!("Idle"), "transition \"trip\": from names \"Idle\""),
            (&|value| value["edges"][0]["at"]["line"] = json!(0), "transition \"trip\": lines are counted from 1"),
            (&|value| value["sources"] = json!([]), "sources does not have src/charge.c"),
            (&|value| value["sources"][1] = value["sources"][0].clone(), "sources has src/charge.c twice"),
            (&|value| value["sources"][1]["path"] = json!("src/other.c"), "sources has \"src/other.c\", which nothing in the diagram is in"),
            (&|value| value["sources"][0]["sha256"] = json!("abc"), "sources needs the SHA-256 digest of src/charge.c"),
        ];
        for (change, expected) in cases {
            let reason = refused(change)?;
            assert!(reason.starts_with(expected), "{expected}: {reason:?}");
        }
        Ok(())
    }

    #[test]
    fn a_diagram_holds_64_states_and_128_transitions() -> Result<()> {
        let at = json!({"path": "src/charge.c", "line": 3});
        let sized = |states: usize, transitions: usize| {
            refused(|value| {
                let nodes: Vec<Value> = (0..states).map(|number| json!({"id": format!("s{number}"), "label": "S", "at": at.clone()})).collect();
                let edges: Vec<Value> =
                    (0..transitions).map(|number| json!({"id": format!("t{number}"), "from": "s0", "to": "s1", "at": at.clone()})).collect();
                value["nodes"] = json!(nodes);
                value["edges"] = json!(edges);
                value["sources"] = json!([{"path": "src/charge.c", "sha256": "a".repeat(64)}]);
            })
        };
        assert_eq!(sized(64, 128)?, "");
        assert_eq!(sized(65, 128)?, "a diagram holds at most 64 states, and this one has 65");
        assert_eq!(sized(64, 129)?, "a diagram holds at most 128 transitions, and this one has 129");
        Ok(())
    }

    #[test]
    fn each_kind_has_its_own_words_and_roles() -> Result<()> {
        assert_eq!(refused(|value| value["nodes"][0]["role"] = json!("start"))?, "state \"idle\": role must be one of initial, final, choice, or left out");
        let as_flow = |role: &str| {
            refused(|value| {
                value["kind"] = json!("flow");
                value["nodes"][0]["role"] = json!(role);
            })
        };
        assert_eq!(as_flow("decision")?, "");
        assert_eq!(as_flow("initial")?, "step \"idle\": role must be one of start, end, decision, or left out");
        Ok(())
    }

    #[test]
    fn a_diagram_is_written_as_it_was_read() -> Result<()> {
        let read = diagram(charging())?;
        assert_eq!(serde_json::to_string(&read)?, serde_json::to_string(&charging())?, "in the same order");
        let refused = |change: &dyn Fn(&mut Value)| {
            let mut value = charging();
            change(&mut value);
            diagram(value).err().map(|error| error.to_string()).unwrap_or_default()
        };
        assert!(refused(&|value| value["nodes"][0]["timeout"] = json!(5)).contains("unknown field `timeout`"), "a state is never shown without a part of it");
        assert!(refused(&|value| value["regions"] = json!([])).contains("unknown field `regions`"), "nor is a diagram");
        Ok(())
    }

    #[test]
    fn the_lines_of_a_file_are_counted_with_and_without_a_last_line_break() -> Result<()> {
        let counts = ["", "a", "a\n", "a\nb", "a\r\n\r\n"].map(|text| Reading::of(text.as_bytes()).map(|read| read.lines).ok());
        assert_eq!(counts, [0, 1, 1, 2, 2].map(Some));
        let long = "line\n".repeat(50_000) + "last";
        let read = Reading::of(long.as_bytes())?;
        assert_eq!((read.lines, read.sha256), (50_001, sidecar::digest(long.as_bytes())), "read in more than one piece");
        Ok(())
    }
}
