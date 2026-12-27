// SPDX-License-Identifier: GPL-3.0-or-later
//! Standalone code intelligence protocol. No debug session or UI dependencies.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

mod agent;
pub use agent::*;

pub const CODE_PROTOCOL_VERSION: u32 = 5;
/// Listed by Hello when the service takes ReloadMany.
pub const RELOAD_MANY: &str = "reload_many";
pub const MAX_FRAME_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_SOURCE_BYTES: usize = 1024 * 1024;
/// Disk parsing is independent of the JSON frame limit. Large unsaved buffers use chunks.
pub const MAX_DISK_SOURCE_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_PAGE_SIZE: usize = 200;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct IndexConfig {
    /// Optional request guard from Inventory; never persisted in the effective scope.
    pub expected_scope_token: Option<String>,
    /// Relative directories to index. Use "." explicitly for the workspace root.
    /// Empty inherits saved roots only when use_saved_scope is true; never means all.
    pub roots: Vec<String>,
    #[serde(default = "default_saved_scope")]
    pub use_saved_scope: bool,
    /// Exact relative directories to exclude, including descendants (not globs).
    pub exclude_directories: Vec<String>,
    /// Relative glob patterns; a directory pattern also excludes descendants.
    pub exclude: Vec<String>,
    /// Project-specific review thresholds and critical path globs.
    pub review: ReviewPolicy,
    /// Glob patterns for .h headers that should use the C++ grammar.
    pub cpp_headers: Vec<String>,
    /// Explicit decoding overrides. Otherwise sources must be UTF-8.
    pub encodings: Vec<SourceEncoding>,
}

fn default_saved_scope() -> bool {
    true
}

impl Default for IndexConfig {
    fn default() -> Self {
        Self {
            expected_scope_token: None,
            roots: Vec::new(),
            use_saved_scope: true,
            exclude_directories: Vec::new(),
            exclude: Vec::new(),
            review: ReviewPolicy::default(),
            cpp_headers: Vec::new(),
            encodings: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SourceEncoding {
    pub pattern: String,
    /// Supported values: utf-8, windows-1252, utf-16le, utf-16be.
    pub encoding: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct ScopeDirectory {
    pub path: String,
    pub files: usize,
    pub source_bytes: u64,
    pub large_files: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OmittedFile {
    pub path: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub id: u64,
    pub command: Command,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Command {
    Hello,
    /// Metadata only; offset zero starts a new preview, later pages reuse it.
    Inventory {
        root: PathBuf,
        offset: usize,
    },
    /// Compare-and-save only scope fields; preserves review and language policy.
    SaveScope {
        root: PathBuf,
        roots: Vec<String>,
        exclude_directories: Vec<String>,
        expected_token: String,
    },
    /// Starts an explicit new comparison baseline from disk.
    Index {
        root: PathBuf,
        config: IndexConfig,
    },
    /// Full latest document text, serialized off the editor thread. None deletes it.
    Update {
        path: String,
        version: u64,
        text: Option<String>,
    },
    /// Read and decode using the backend's project policy; no source in the frame.
    Reload {
        path: String,
        version: u64,
    },
    /// Reload of several files as one revision, so the graph is made once for all
    /// of them. Hello lists it when the service knows it.
    ReloadMany {
        paths: Vec<String>,
        version: u64,
    },
    /// Assemble one bounded UTF-8 document without exceeding the frame limit.
    UpdateChunk {
        path: String,
        version: u64,
        offset: usize,
        text: String,
        complete: bool,
    },
    /// Returns a bounded projection; never the entire graph.
    Query {
        search: String,
        offset: usize,
    },
    /// Page diagnostic paths separately from graph projections.
    Diagnostics {
        offset: usize,
    },
    Impact {
        symbol: Option<String>,
    },
    /// Pages of one immutable revision; indices in edges refer to the full node array.
    Graph {
        node_offset: usize,
        edge_offset: usize,
        revision: Option<u64>,
    },
    /// Traverses each snapshot independently. Numeric references belong to this revision.
    Focus {
        target: FocusTarget,
        revision: u64,
    },
    /// Versioned agent reports over the same graph used by editor projections.
    Analyze {
        query: AgentQuery,
        #[serde(default)]
        expected_snapshot: Option<String>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Response {
    pub id: u64,
    pub protocol: u32,
    pub revision: u64,
    pub result: Option<Output>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Output {
    Hello {
        version: String,
        /// The commands this service knows beyond the ones every service of its
        /// protocol version has. A client uses them only when they are listed.
        #[serde(default)]
        commands: Vec<String>,
    },
    Inventory {
        directories: Vec<ScopeDirectory>,
        total: usize,
        complete: bool,
        warnings: Vec<String>,
        config: IndexConfig,
        token: String,
    },
    ScopeSaved {
        token: String,
    },
    ChunkAccepted,
    Status {
        coverage: Coverage,
    },
    /// The files of a ReloadMany that were not taken keep their last facts.
    Reloaded {
        coverage: Coverage,
        refused: Vec<OmittedFile>,
    },
    Diagnostics {
        coverage: Coverage,
    },
    Symbols {
        symbols: Vec<Symbol>,
        total: usize,
        coverage: Coverage,
    },
    Graph {
        nodes: Vec<GraphNode>,
        edges: Vec<GraphEdge>,
        node_total: usize,
        edge_total: usize,
    },
    Focus {
        focus: GraphFocus,
        coverage: Coverage,
    },
    Impact {
        rows: Vec<ImpactRow>,
        truncated: bool,
        coverage: Coverage,
    },
    Analysis {
        report: Box<AgentReport>,
    },
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct Coverage {
    pub files: usize,
    pub functions: usize,
    #[serde(default)]
    pub symbols: usize,
    #[serde(default)]
    pub symbol_kinds: std::collections::BTreeMap<SymbolKind, usize>,
    #[serde(default)]
    pub omitted_symbols: usize,
    #[serde(default)]
    pub candidate_references: usize,
    #[serde(default)]
    pub unresolved_references: usize,
    #[serde(default)]
    pub changed_symbols: usize,
    pub candidate_calls: usize,
    pub unresolved_calls: usize,
    pub indirect_calls: usize,
    #[serde(default)]
    pub unexpanded_macros: usize,
    pub syntax_errors: Vec<String>,
    #[serde(default)]
    pub syntax_error_count: usize,
    pub unsupported_changes: Vec<String>,
    #[serde(default)]
    pub unsupported_change_count: usize,
    pub skipped_files: usize,
    #[serde(default)]
    pub omitted_files: Vec<OmittedFile>,
    #[serde(default)]
    pub omitted_file_count: usize,
    pub changed_functions: usize,
    /// Always partial until compilation-aware semantic analysis is available.
    pub limitations: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Symbol {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub kind: SymbolKind,
    pub path: String,
    /// One-based, inclusive declaration extent.
    pub start_line: u32,
    pub end_line: u32,
    pub direct_callers: usize,
    #[serde(default)]
    pub direct_dependents: usize,
    pub changed: bool,
}

#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum SymbolKind {
    #[default]
    Function,
    Method,
    Struct,
    Class,
    Union,
    Enum,
    EnumVariant,
    Typedef,
    TypeAlias,
    Trait,
    Module,
    Namespace,
    Constant,
    Static,
    Variable,
    Field,
    Macro,
}

impl SymbolKind {
    pub fn callable(self) -> bool {
        matches!(self, Self::Function | Self::Method)
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Function => "function",
            Self::Method => "method",
            Self::Struct => "struct",
            Self::Class => "class",
            Self::Union => "union",
            Self::Enum => "enum",
            Self::EnumVariant => "enum_variant",
            Self::Typedef => "typedef",
            Self::TypeAlias => "type_alias",
            Self::Trait => "trait",
            Self::Module => "module",
            Self::Namespace => "namespace",
            Self::Constant => "constant",
            Self::Static => "static",
            Self::Variable => "variable",
            Self::Field => "field",
            Self::Macro => "macro",
        }
    }
}

#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum RelationKind {
    #[default]
    Calls,
    References,
    UsesType,
    UsesMacro,
}
impl RelationKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Calls => "calls",
            Self::References => "references",
            Self::UsesType => "uses_type",
            Self::UsesMacro => "uses_macro",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ImpactRow {
    pub symbol: Symbol,
    pub depth: usize,
    /// The next dependency toward a seed, from this same snapshot only.
    pub via: Option<String>,
    pub snapshot: String,
}

/// Snapshot membership flags, also used by highlighted edges.
pub const BASELINE: u8 = 1;
pub const CURRENT: u8 = 2;
pub const MAX_EDGE_PAGE_SIZE: usize = 1_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum FocusTarget {
    None,
    Edits,
    Symbol {
        id: String,
    },
    /// One-based editor location; a location outside a function has no seeds.
    Location {
        path: String,
        line: u32,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct GraphNode {
    pub symbol: Symbol,
    pub snapshots: u8,
    pub baseline_boundary: CallBoundary,
    pub current_boundary: CallBoundary,
}

/// Missing targets are unknown, not proof that a call enters an excluded directory.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct CallBoundary {
    pub unresolved_calls: u32,
    pub indirect_calls: u32,
    #[serde(default)]
    pub unexpanded_macros: u32,
    #[serde(default)]
    pub unresolved_references: u32,
    /// At most three unresolved call names, each limited to 80 characters.
    pub examples: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GraphEdge {
    pub caller: u32,
    pub callee: u32,
    pub snapshots: u8,
    #[serde(default)]
    pub relation: RelationKind,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct GraphFocus {
    pub seeds: Vec<u32>,
    /// Sparse [node index, shortest depth] pairs across independently walked snapshots.
    pub upstream: Vec<[u32; 2]>,
    /// Dependencies are context, not a claim that they are affected by an edit.
    pub downstream: Vec<[u32; 2]>,
    /// Sparse [edge index, snapshot membership] pairs; never traverse their union.
    pub edges: Vec<[u32; 2]>,
    /// Bounded representative shortest chains, not an enumeration of every path.
    pub paths: Vec<GraphPath>,
    pub paths_truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct GraphPath {
    pub nodes: Vec<u32>,
    pub snapshot: u8,
    pub upstream: bool,
}
