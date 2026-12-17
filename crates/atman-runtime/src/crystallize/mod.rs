//! Self-crystallizing `.at` skills: extract proven multi-step workflows from a Session's active
//! causal journal branch, prune dead-ends and reverted branches, align matched `Confession`
//! mitigations, redact sensitive literals, emit clean `.at` DSL code, and enforce mandatory
//! `validate` + `lint_file` + red-line gates before writing to `.atman/commands/<name>.at`.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use uuid::Uuid;

use crate::error::RuntimeError;

pub mod codegen;
pub mod dag;

pub use codegen::{audit_red_lines, emit_verified_skill, validate_and_lint_at_source};
pub use dag::{ExtractWorkflowInput, extract_causal_workflow};

const RESERVED_SKILL_NAMES: &[&str] = &[
    "agent",
    "subagent",
    "quickask",
    "spec",
    "sentinel",
    "teleport",
    "crystallize",
    "flow",
    "describe",
    "when",
    "loop",
    "return",
    "contract",
    "use",
    "true",
    "false",
    "fanout",
    "continue",
    "break",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CrystallizeScope {
    #[default]
    Project,
    User,
}

impl CrystallizeScope {
    pub fn parse(raw: Option<&str>) -> Result<Self, RuntimeError> {
        match raw.map(str::trim).filter(|s| !s.is_empty()) {
            None | Some("project") => Ok(Self::Project),
            Some("user") => Ok(Self::User),
            Some(other) => Err(RuntimeError::ToolFailed(format!(
                "flow.crystallize: invalid scope `{other}` (expected `project` or `user`)"
            ))),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Project => "project",
            Self::User => "user",
        }
    }
}

/// Normalize a user-supplied skill name into a valid `.at` snake_case identifier matching
/// `<name>.at` -> `flow <name>(...)` 1-to-1 for `resolve_command`.
pub fn normalize_skill_name(raw: &str) -> Result<String, RuntimeError> {
    let trimmed = raw.trim().trim_start_matches('/');
    let trimmed = trimmed.strip_suffix(".at").unwrap_or(trimmed);
    let mut out = String::with_capacity(trimmed.len());
    let mut last_underscore = true;
    for ch in trimmed.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            last_underscore = false;
        } else if (ch == '_' || ch == '-' || ch.is_whitespace()) && !last_underscore {
            out.push('_');
            last_underscore = true;
        }
    }
    while out.ends_with('_') {
        out.pop();
    }
    if out.is_empty() || out.len() > 63 {
        return Err(RuntimeError::ToolFailed(
            "flow.crystallize: skill `name` must normalize to 1..=63 ASCII letters/digits/underscores"
                .into(),
        ));
    }
    if !out.bytes().next().is_some_and(|b| b.is_ascii_lowercase()) {
        return Err(RuntimeError::ToolFailed(format!(
            "flow.crystallize: skill `{out}` must start with an ASCII letter"
        )));
    }
    if RESERVED_SKILL_NAMES.contains(&out.as_str()) {
        return Err(RuntimeError::ToolFailed(format!(
            "flow.crystallize: `{out}` is a reserved Atman command or keyword; choose another skill name"
        )));
    }
    Ok(out)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtractedParameter {
    pub name: String,
    pub default_value: String,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EffectiveStep {
    pub step_index: usize,
    pub tool: String,
    pub args: Map<String, Value>,
    pub requires_shell: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NegativeStep {
    pub tool: String,
    pub error_excerpt: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfessionGuard {
    pub id: String,
    pub trigger: String,
    pub rule_violated: String,
    pub mitigation: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CrystallizedPlan {
    pub skill_name: String,
    pub session_id: Uuid,
    pub effective_steps: Vec<EffectiveStep>,
    pub negative_lessons: Vec<NegativeStep>,
    pub confession_guards: Vec<ConfessionGuard>,
    pub parameters: Vec<ExtractedParameter>,
    pub redacted_hits: usize,
    pub requires_shell: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VerifiedSkillArtifact {
    pub skill_name: String,
    pub source: String,
    pub warnings: Vec<String>,
    pub plan: CrystallizedPlan,
}
