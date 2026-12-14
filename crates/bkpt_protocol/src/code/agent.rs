// SPDX-License-Identifier: GPL-3.0-or-later
use super::{CallBoundary, Coverage, Symbol};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct ReviewPolicy {
    pub medium_direct: usize,
    pub medium_total: usize,
    pub high_direct: usize,
    pub high_total: usize,
    /// Workspace-relative globs. Only an explicit rule assigns CRITICAL.
    pub critical_paths: Vec<String>,
}
impl Default for ReviewPolicy {
    fn default() -> Self {
        Self {
            medium_direct: 5,
            medium_total: 30,
            high_direct: 15,
            high_total: 100,
            critical_paths: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct SymbolSelector {
    pub kind: Option<super::SymbolKind>,
    pub id: Option<String>,
    pub name: Option<String>,
    pub path: Option<String>,
    #[schemars(range(min = 1))]
    pub line: Option<u32>,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    #[default]
    Upstream,
    Downstream,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct QueryBounds {
    #[schemars(range(min = 1, max = 64))]
    pub depth: usize,
    #[schemars(range(min = 1, max = 200))]
    pub limit: usize,
    #[schemars(range(max = 1000000))]
    pub offset: usize,
}
impl Default for QueryBounds {
    fn default() -> Self {
        Self {
            depth: 8,
            limit: 50,
            offset: 0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum AgentQuery {
    Status,
    Search {
        search: String,
        #[serde(default)]
        bounds: QueryBounds,
    },
    Context {
        symbol: SymbolSelector,
        #[serde(default)]
        bounds: QueryBounds,
    },
    Impact {
        symbol: SymbolSelector,
        #[serde(default)]
        direction: Direction,
        #[serde(default)]
        bounds: QueryBounds,
    },
    Changes {
        #[serde(default)]
        bounds: QueryBounds,
    },
    Paths {
        from: SymbolSelector,
        to: SymbolSelector,
        #[serde(default)]
        bounds: QueryBounds,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct AnalysisIdentity {
    pub report_version: u32,
    pub workspace: String,
    pub scope_id: String,
    pub snapshot_id: String,
    pub baseline_id: String,
    pub revision: u64,
    pub source: String,
    pub languages: BTreeMap<String, usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct SymbolDetails {
    pub symbol: Symbol,
    /// Evidence about this source file, independent of diagnostic pagination.
    #[serde(default)]
    pub source_incomplete: bool,
    pub language: String,
    pub source_hash: String,
    pub snapshot: String,
    pub boundary: CallBoundary,
    pub unexpanded_macros: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct SearchMatch {
    pub id: String,
    pub score: u32,
    pub matched_terms: Vec<String>,
    pub path: String,
    pub line: u32,
    pub excerpt: String,
    pub method: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct CallEvidence {
    pub caller: String,
    pub callee: String,
    pub path: String,
    pub line: u32,
    pub column: u32,
    pub relation: String,
    pub confidence: String,
    pub snapshot: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct AffectedSymbol {
    pub symbol: SymbolDetails,
    pub depth: usize,
    pub via: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct EvidencePath {
    pub symbols: Vec<String>,
    pub snapshot: String,
    pub meaning: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ReviewPriority {
    Low,
    Medium,
    High,
    Critical,
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct RiskAssessment {
    pub priority: ReviewPriority,
    pub observed_priority: ReviewPriority,
    pub policy: String,
    pub reasons: Vec<String>,
    pub confidence: String,
    pub safety_claim: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ImpactSummary {
    /// Direct dependency counts by relation; a dependent may participate in several kinds.
    #[serde(default)]
    pub relations: BTreeMap<super::RelationKind, usize>,
    pub seeds: usize,
    pub direct: usize,
    pub transitive: usize,
    pub modules: usize,
    pub changed_functions: usize,
    pub unsupported_files: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ModuleImpact {
    pub path: String,
    pub direct: usize,
    pub transitive: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AgentData {
    Status {
        supported_languages: Vec<String>,
        capabilities: Vec<String>,
    },
    Symbols {
        symbols: Vec<SymbolDetails>,
        #[serde(default)]
        matches: Vec<SearchMatch>,
        total: usize,
        next_offset: Option<usize>,
    },
    Selection {
        status: String,
        candidates: Vec<SymbolDetails>,
        total: usize,
        next_offset: Option<usize>,
    },
    Context {
        target: SymbolDetails,
        incoming: Vec<CallEvidence>,
        outgoing: Vec<CallEvidence>,
        incoming_total: usize,
        #[serde(default)]
        callers_total: usize,
        #[serde(default)]
        dependents_total: usize,
        outgoing_total: usize,
        #[serde(default)]
        callees_total: usize,
        #[serde(default)]
        dependencies_total: usize,
        next_offset: Option<usize>,
    },
    Impact {
        summary: ImpactSummary,
        risk: RiskAssessment,
        direction: Direction,
        seeds: Vec<SymbolDetails>,
        seeds_next_offset: Option<usize>,
        affected: Vec<AffectedSymbol>,
        affected_total: usize,
        /// Unique symbols across both snapshots, independent of evidence-row pagination.
        #[serde(default)]
        affected_unique_total: usize,
        next_offset: Option<usize>,
        modules: Vec<ModuleImpact>,
        modules_next_offset: Option<usize>,
        paths: Vec<EvidencePath>,
        paths_truncated: bool,
        frontier: usize,
    },
    Paths {
        paths: Vec<EvidencePath>,
        total: usize,
        next_offset: Option<usize>,
        frontier: usize,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct AgentReport {
    pub identity: AnalysisIdentity,
    pub coverage: Coverage,
    pub baseline_coverage: Coverage,
    pub partial: bool,
    pub truncated: bool,
    pub warnings: Vec<String>,
    pub data: AgentData,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReplyDetail {
    #[default]
    Compact,
    Full,
}

/// Agent transport format. The editor's version-3 AgentReport remains compatible.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct AgentReply {
    pub detail: ReplyDetail,
    pub identity: AnalysisIdentity,
    pub coverage: Coverage,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub baseline_coverage: Option<Coverage>,
    /// When true, baseline counts match current counts; current limitations still apply.
    pub baseline_coverage_matches_current: bool,
    pub partial: bool,
    pub truncated: bool,
    pub warnings: Vec<String>,
    pub data: AgentData,
}

impl AgentReply {
    pub fn from_report(report: AgentReport, detail: ReplyDetail) -> Self {
        let mut current = report.coverage.clone();
        let mut baseline = report.baseline_coverage.clone();
        current.limitations.clear();
        baseline.limitations.clear();
        let same = serde_json::to_value(current).ok() == serde_json::to_value(baseline).ok();
        Self {
            detail,
            identity: report.identity,
            coverage: report.coverage,
            baseline_coverage: if same && matches!(detail, ReplyDetail::Compact) {
                None
            } else {
                Some(report.baseline_coverage)
            },
            baseline_coverage_matches_current: same,
            partial: report.partial,
            truncated: report.truncated,
            warnings: report.warnings,
            data: report.data,
        }
    }
}
