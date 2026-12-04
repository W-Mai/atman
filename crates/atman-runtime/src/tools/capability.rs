//! Request-scoped discovery and invocation of deferred tools.

use std::{cmp::Reverse, collections::BTreeMap, sync::Arc};

use serde_json::{Value as Json, json};

use crate::{
    SchedulingClaims,
    error::RuntimeError,
    tool::{BoxFut, Tier, Tool, ToolArgs, ToolCtx, ToolResult, ToolSpec},
    value::{Value, ValueJson},
};

pub(crate) const SEARCH: &str = "capability.search";
pub(crate) const DESCRIBE: &str = "capability.describe";
pub(crate) const CALL: &str = "capability.call";
pub(crate) const NAMES: [&str; 3] = [SEARCH, DESCRIBE, CALL];

pub(crate) fn can_defer(name: &str) -> bool {
    !NAMES.contains(&name)
        && !super::mcp::CONTROL_TOOL_NAMES.contains(&name)
        && !matches!(name, "dispatch_all" | "extract_tool_uses" | "final.answer")
}

pub(crate) struct ToolCatalog {
    fingerprint: String,
    entries: BTreeMap<String, CatalogTool>,
}

struct CatalogTool {
    tool: Arc<dyn Tool>,
    spec: ToolSpec,
    fingerprint: String,
}

impl ToolCatalog {
    pub(crate) fn capture(
        edition: &crate::tool::RegisteredTools,
        selected: Vec<Arc<dyn Tool>>,
    ) -> Result<Self, RuntimeError> {
        let entries = selected
            .into_iter()
            .map(|tool| {
                // The wrapper carries the model intent. The described leaf takes only its business input.
                let mut input_schema = tool.input_schema();
                crate::tool::canonicalize_json_object_keys(&mut input_schema);
                let spec = ToolSpec {
                    name: tool.name().to_string(),
                    description: tool.description().map(str::to_string),
                    input_schema,
                };
                let wire = serde_json::to_vec(&spec).map_err(|error| failed(error.to_string()))?;
                let fingerprint = blake3::hash(&wire).to_hex().to_string();
                Ok((
                    spec.name.clone(),
                    CatalogTool {
                        tool,
                        spec,
                        fingerprint,
                    },
                ))
            })
            .collect::<Result<BTreeMap<_, _>, RuntimeError>>()?;
        let mut digest = blake3::Hasher::new_derive_key("atman deferred tool catalog v1");
        digest.update(edition.revision().as_bytes());
        for entry in entries.values() {
            digest.update(entry.fingerprint.as_bytes());
        }
        Ok(Self {
            fingerprint: digest.finalize().to_hex().to_string(),
            entries,
        })
    }

    fn reference(&self, entry: &CatalogTool) -> Json {
        json!({
            "name": entry.spec.name,
            "version": self.fingerprint,
            "fingerprint": entry.fingerprint,
        })
    }

    fn get(&self, args: &ToolArgs) -> Result<&CatalogTool, RuntimeError> {
        let Some(Value::Struct(reference)) = args.named("ref") else {
            return Err(failed("provide a tool ref returned by capability.search"));
        };
        let get = |key: &str| {
            reference.iter().find_map(|(name, value)| match value {
                Value::Str(value) if name == key => Some(value.as_str()),
                _ => None,
            })
        };
        let entry = get("name").and_then(|name| self.entries.get(name));
        match entry {
            Some(entry)
                if get("version") == Some(self.fingerprint.as_str())
                    && get("fingerprint") == Some(entry.fingerprint.as_str()) =>
            {
                Ok(entry)
            }
            _ => Err(failed(
                "tool ref is stale or outside this request. Search the current capability catalog.",
            )),
        }
    }

    fn search(&self, args: &ToolArgs) -> Result<Value, RuntimeError> {
        let query = match args.named("query") {
            None => String::new(),
            Some(Value::Str(value)) if value.len() <= 1024 => value.trim().to_lowercase(),
            _ => return Err(failed("query must be text of at most 1024 bytes")),
        };
        let limit = match args.named("limit") {
            None => 12,
            Some(Value::Int(count @ 1..=50)) => *count as usize,
            _ => return Err(failed("limit must be an integer between 1 and 50")),
        };
        let mut hash = blake3::Hasher::new_derive_key("atman capability search page v2");
        hash.update(self.fingerprint.as_bytes());
        hash.update(query.as_bytes());
        let digest = hash.finalize().to_hex();
        let offset = match args.named("cursor") {
            None => 0,
            Some(Value::Str(cursor)) => cursor
                .rsplit_once(':')
                .filter(|(view, _)| *view == digest.as_str())
                .and_then(|(_, offset)| offset.parse::<usize>().ok())
                .filter(|offset| *offset <= self.entries.len())
                .ok_or_else(|| failed("cursor does not belong to this capability query"))?,
            _ => return Err(failed("cursor must be text")),
        };
        let mut terms: Vec<_> = query.split_whitespace().collect();
        terms.sort_unstable();
        terms.dedup();
        let mut ranked: Vec<_> = self
            .entries
            .values()
            .filter_map(|entry| {
                if terms.is_empty() {
                    return Some(((false, 0, 0), entry));
                }
                let description = entry
                    .spec
                    .description
                    .as_deref()
                    .unwrap_or("")
                    .to_lowercase();
                let name = entry.spec.name.to_lowercase();
                let mut matched_terms = 0;
                let mut matched_name_terms = 0;
                for &term in &terms {
                    let name_matches = name.contains(term);
                    matched_name_terms += usize::from(name_matches);
                    matched_terms += usize::from(name_matches || description.contains(term));
                }
                (matched_terms > 0)
                    .then_some(((name == query, matched_terms, matched_name_terms), entry))
            })
            .collect();
        // Stable sorting keeps equal scores in catalog name order across pages.
        ranked.sort_by_key(|(rank, _)| Reverse(*rank));
        let mut matching = ranked.into_iter().skip(offset).map(|(_, entry)| entry);
        let page: Vec<_> = matching.by_ref().take(limit).map(|entry| json!({
            "kind": "tool",
            "name": entry.spec.name,
            "summary": entry.spec.description.as_deref().unwrap_or("").chars().take(240).collect::<String>(),
            "ref": self.reference(entry)
        })).collect();
        let next = matching
            .next()
            .map(|_| format!("{digest}:{}", offset + page.len()));
        Ok(Value::from_json(
            json!({"entries": page, "next_cursor": next}),
        ))
    }

    fn describe(&self, args: &ToolArgs) -> Result<Value, RuntimeError> {
        let entry = self.get(args)?;
        Ok(Value::from_json(json!({
            "kind": "tool",
            "ref": self.reference(entry),
            "tool": entry.spec,
        })))
    }
}

fn failed(reason: impl Into<String>) -> RuntimeError {
    RuntimeError::ToolFailed(format!("capability catalog: {}", reason.into()))
}

fn catalog(ctx: &ToolCtx) -> Result<&ToolCatalog, RuntimeError> {
    ctx.model_tool_catalog
        .as_deref()
        .ok_or_else(|| failed("no deferred capability scope was exposed"))
}

pub(crate) fn resolve_call(
    args: &ToolArgs,
    ctx: &ToolCtx,
) -> Result<(Arc<dyn Tool>, ToolArgs), RuntimeError> {
    let entry = catalog(ctx)?.get(args)?;
    validate_current(&entry.tool, ctx)?;
    let named = match args.named("input") {
        Some(Value::Struct(fields)) => fields.clone(),
        _ => {
            return Err(failed(
                "tool input must be an object matching its described schema",
            ));
        }
    };
    Ok((
        entry.tool.clone(),
        ToolArgs {
            positional: Vec::new(),
            named,
        },
    ))
}

pub(crate) fn validate_current(tool: &Arc<dyn Tool>, ctx: &ToolCtx) -> Result<(), RuntimeError> {
    if ctx
        .registry
        .as_ref()
        .and_then(|registry| registry.get(tool.name()))
        .is_some_and(|registered| Arc::ptr_eq(&registered, tool))
    {
        Ok(())
    } else {
        Err(failed(
            "the referenced tool changed. Search and describe it again before calling.",
        ))
    }
}

pub(super) struct Capability(pub &'static str);

fn ref_schema() -> Json {
    json!({
        "type": "object",
        "properties": {
            "name": {"type":"string"},
            "version": {"type":"string"},
            "fingerprint": {"type":"string"}
        },
        "required": ["name", "version", "fingerprint"],
        "additionalProperties": false
    })
}

impl Tool for Capability {
    fn name(&self) -> &str {
        self.0
    }

    fn tier(&self) -> Tier {
        Tier::Zero
    }

    fn description(&self) -> Option<&str> {
        Some(match self.0 {
            SEARCH => {
                "Find deferred tools by exact name or short keywords. Returns ranked entries and refs, with a cursor for more matches."
            }
            DESCRIBE => {
                "Get the complete input schema for a tool ref returned by capability.search."
            }
            _ => {
                "Call a deferred tool using its ref and an input object matching its described schema. Normal tool permissions apply."
            }
        })
    }

    fn requires_call_intent(&self) -> bool {
        self.0 == CALL
    }

    fn input_schema(&self) -> Json {
        match self.0 {
            SEARCH => json!({
                "type":"object",
                "properties": {
                    "query": {"type":"string", "description":"Exact tool name (for example, bash.spawn) or one or two keywords. An empty query lists tools by name."},
                    "limit": {"type":"integer", "minimum":1, "maximum":50, "default":12},
                    "cursor":{"type":"string", "description":"Continue from next_cursor using the same query."}
                },
                "additionalProperties":false,
            }),
            DESCRIBE => json!({
                "type":"object", "properties":{"ref":ref_schema()},
                "required":["ref"], "additionalProperties":false
            }),
            _ => json!({
                "type":"object", "properties":{"ref":ref_schema(), "input":{"type":"object"}},
                "required":["ref", "input"], "additionalProperties":false
            }),
        }
    }

    fn scheduling_claims(
        &self,
        _args: &ToolArgs,
        _ctx: &ToolCtx,
    ) -> Result<SchedulingClaims, RuntimeError> {
        Ok(SchedulingClaims::declared([]))
    }

    fn call<'a>(&'a self, args: ToolArgs, ctx: &'a ToolCtx) -> BoxFut<'a, ToolResult> {
        Box::pin(async move {
            match self.0 {
                SEARCH => catalog(ctx)?.search(&args),
                DESCRIBE => catalog(ctx)?.describe(&args),
                _ => Err(failed(
                    "deferred calls must run through model tool dispatch",
                )),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tool::ToolRegistry;
    use crate::tools::{bash_bg, term};

    #[test]
    fn search_prefers_exact_names_and_pages_partial_matches() {
        let registry = ToolRegistry::new();
        let selected: Vec<Arc<dyn Tool>> = vec![
            Arc::new(bash_bg::BashSpawn),
            Arc::new(bash_bg::BashStatus),
            Arc::new(term::TermSpawn),
        ];
        for tool in &selected {
            registry.register(tool.clone());
        }
        let catalog = ToolCatalog::capture(&registry.snapshot(), selected).unwrap();
        let search = |query: &str, cursor: Option<&str>| {
            let mut named = vec![
                ("query".into(), Value::Str(query.into())),
                ("limit".into(), Value::Int(1)),
            ];
            if let Some(cursor) = cursor {
                named.push(("cursor".into(), Value::Str(cursor.into())));
            }
            catalog
                .search(&ToolArgs {
                    positional: Vec::new(),
                    named,
                })?
                .to_json()
        };

        let exact = search(" BASH.STATUS ", None).unwrap();
        assert_eq!(exact["entries"][0]["name"], "bash.status");
        let full = search("shell bash", None).unwrap();
        assert_eq!(full["entries"][0]["name"], "bash.spawn");

        let query = "run shell command execute terminal bash";
        let first = search(query, None).unwrap();
        assert_eq!(first["entries"][0]["name"], "bash.spawn");
        let cursor = first["next_cursor"].as_str().unwrap();
        let second = search(query, Some(cursor)).unwrap();
        assert_eq!(second["entries"][0]["name"], "term.spawn");
        assert!(search("shell bash", Some(cursor)).is_err());
        assert_eq!(
            search("unrelated-keyword", None).unwrap()["entries"],
            json!([])
        );
    }
}
