//! Unified local & remote conversation history tools: `memory.history.search`,
//! `memory.history.read`, and `memory.history.count`.
//!
//! Local persistent sessions inspect `RuntimeStore` / `history_search` directly without attaching
//! execution owners; remote Hosts use read-only `flow.conversation`, `flow.history_search`, and
//! `host.history_search` RPCs gated on `FlowAction::ReadContext`.

use uuid::Uuid;

use crate::{
    error::RuntimeError,
    flow_store::access::{AccessTarget, FlowAction},
    message::Message,
    remote_host::{
        DEFAULT_CONVERSATION_MAX_PAGES, RemoteHistoryScope, connect_authorized,
        parse_remote_handle, remote_host_arg,
    },
    tool::{BoxFut, Tier, Tool, ToolArgs, ToolCtx, ToolResult},
    value::{AtmanPayload, Value},
};

use super::required_string;

#[derive(Clone, Copy, Eq, PartialEq)]
enum HistoryScope {
    Session,
    Project,
    Host,
}

fn parse_history_scope(args: &ToolArgs) -> HistoryScope {
    match args.named("scope") {
        Some(Value::Str(s)) if s == "project" => HistoryScope::Project,
        Some(Value::Str(s)) if s == "host" => HistoryScope::Host,
        _ => HistoryScope::Session,
    }
}

fn parse_role_filter(args: &ToolArgs) -> Option<Vec<String>> {
    match args.named("role_filter") {
        Some(Value::Str(s)) if !s.is_empty() => {
            let roles: Vec<String> = s
                .split(',')
                .map(|t| t.trim().to_lowercase())
                .filter(|t| !t.is_empty())
                .collect();
            (!roles.is_empty()).then_some(roles)
        }
        _ => None,
    }
}

fn filter_messages_by_role(mut messages: Vec<Message>, role_filter: Option<&[String]>) -> Vec<Message> {
    if let Some(roles) = role_filter
        && !roles.is_empty()
    {
        messages.retain(|msg| roles.iter().any(|role| role == msg.role.as_str()));
    }
    messages
}

fn resolve_local_history_session_id(
    args: &ToolArgs,
    ctx: &ToolCtx,
    tool_name: &str,
) -> Result<String, RuntimeError> {
    if let Some(Value::Str(sid)) = args.named("session_id")
        && !sid.trim().is_empty()
    {
        return Ok(sid.trim().to_owned());
    }
    if let Ok(Some(client)) = ctx.instance_client() {
        return Ok(client.source().session_id.0.to_string());
    }
    if let Some(sid) = ctx.session_id.as_deref()
        && !sid.trim().is_empty()
    {
        return Ok(sid.trim().to_owned());
    }
    if let Some(current_dir) = ctx.session_dir.as_ref() {
        return Ok(current_dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default());
    }
    Err(RuntimeError::ToolFailed(format!(
        "{tool_name}: no session dir or session id on context"
    )))
}

fn load_persistent_session_messages(
    data_dir: &std::path::Path,
    target_session: Uuid,
    preferred_flow: Option<crate::flow_store::FlowInstanceId>,
) -> Result<Option<Vec<Message>>, RuntimeError> {
    let read = match crate::flow_store::RuntimeStore::inspect_session(data_dir, target_session) {
        Ok(read) => read,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(RuntimeError::ToolFailed(format!(
                "history: inspect session {target_session}: {err}"
            )));
        }
    };
    let flow_id = preferred_flow
        .filter(|id| read.projection.flows.iter().any(|entry| entry.id == *id))
        .or_else(|| read.projection.default_flow.clone())
        .or_else(|| read.projection.flows.first().map(|entry| entry.id.clone()));
    let Some(flow_id) = flow_id else {
        return Ok(Some(Vec::new()));
    };
    let mut messages = Vec::new();
    read.inspect_flow_updates(&flow_id, |_, facts| {
        for update in facts {
            for msg in update.shared_messages() {
                if msg.origin != crate::message::MessageOrigin::Internal {
                    messages.push(msg.clone());
                }
            }
            if let crate::flow_store::view::FlowUpdate::LegacyRecords(records) = update {
                for record in records {
                    if let Some(event) = record.project_event()? {
                        match event {
                            crate::event::Event::UserMsg { message, .. }
                            | crate::event::Event::AssistantMsg { message, .. }
                            | crate::event::Event::ToolResultMsg { message, .. }
                            | crate::event::Event::SystemMsg { message, .. }
                            | crate::event::Event::DeferredFormApplied { message, .. } => {
                                if message.origin != crate::message::MessageOrigin::Internal {
                                    messages.push(message);
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
        }
        Ok(())
    })
    .map_err(|err| {
        RuntimeError::ToolFailed(format!(
            "history: inspect flow {target_session}/{flow_id}: {err}"
        ))
    })?;
    Ok(Some(messages))
}

/// Shared loader for `memory.history.read` and `memory.history.count`.
/// Returns `Ok(Some(messages))` when served by either a remote Host (`flow.conversation`) or a
/// local persistent `FlowStore`, or `Ok(None)` when legacy `ctx.history_store` should be consulted.
async fn load_persistent_or_remote_messages(
    args: &ToolArgs,
    ctx: &ToolCtx,
    tool_name: &str,
    role_filter: Option<&[String]>,
) -> Result<Option<Vec<Message>>, RuntimeError> {
    let explicit_host = remote_host_arg(args);
    let raw_sid = args.named("session_id").and_then(|v| match v {
        Value::Str(s) if !s.trim().is_empty() => Some(s.trim()),
        _ => None,
    });

    // --- Remote Host branch (read-only `session.flows` + `flow.conversation`) ---
    if let Some(raw) = raw_sid
        && let Some((host, sid, maybe_iid)) = parse_remote_handle(raw, explicit_host.as_deref())
            .map_err(|e| RuntimeError::ToolFailed(format!("{tool_name}: {e:#}")))?
    {
        let (_, remote) =
            connect_authorized(ctx, &host, &[FlowAction::ReadContext], tool_name).await?;
        let iid = match maybe_iid {
            Some(id) => id,
            None => remote
                .resolve_default_flow_readonly(sid)
                .await
                .map_err(|e| RuntimeError::ToolFailed(format!("{tool_name}: {e:#}")))?,
        };
        let messages = remote
            .read_conversation(sid, iid, DEFAULT_CONVERSATION_MAX_PAGES)
            .await
            .map_err(|e| RuntimeError::ToolFailed(format!("{tool_name}: {e:#}")))?;
        return Ok(Some(filter_messages_by_role(messages, role_filter)));
    }
    if explicit_host.is_some() {
        return Err(RuntimeError::ToolFailed(format!(
            "{tool_name}: remote history access requires `session_id` (from flow.sessions)"
        )));
    }

    // --- Local persistent FlowStore branch ---
    let session_id = resolve_local_history_session_id(args, ctx, tool_name)?;
    if let Ok(Some(client)) = ctx.instance_client()
        && let Ok(target_uuid) = Uuid::parse_str(&session_id)
    {
        let is_self = target_uuid == client.source().session_id.0;
        if !is_self
            && !client.allows_scope(&AccessTarget::Session(target_uuid), FlowAction::ReadContext)
        {
            return Err(RuntimeError::ToolFailed(format!(
                "permission denied: read_context on session {target_uuid} is not authorized"
            )));
        }
        let data_hint = ctx.runtime_data_dir.as_deref().or(ctx.data_root.as_deref());
        if let Some(data_dir) = client.resolve_data_dir(data_hint) {
            let preferred_flow = is_self.then(|| client.source().instance_id.clone());
            let persistent = tokio::task::spawn_blocking(move || {
                load_persistent_session_messages(&data_dir, target_uuid, preferred_flow)
            })
            .await
            .map_err(|e| RuntimeError::ToolFailed(format!("{tool_name}: {e}")))??;

            if let Some(messages) = persistent {
                return Ok(Some(filter_messages_by_role(messages, role_filter)));
            }
        }
    }
    Ok(None)
}

fn format_history_page(messages: Vec<Message>, total: u64, offset: usize, limit: usize) -> Value {
    let item_count = messages.len();
    let items: Vec<Value> = messages
        .into_iter()
        .map(|message| Value::Host(AtmanPayload::Message(message)))
        .collect();
    let start = offset;
    let end = if item_count == 0 {
        start
    } else {
        start + item_count - 1
    };
    let header = format!("[history: turns {start}-{end} of {total}]");
    Value::Struct(vec![
        ("total".into(), Value::Int(total as i64)),
        ("offset".into(), Value::Int(offset as i64)),
        ("limit".into(), Value::Int(limit as i64)),
        ("header".into(), Value::Str(header)),
        ("items".into(), Value::List(items)),
    ])
}

pub struct MemoryHistorySearch;

impl Tool for MemoryHistorySearch {
    fn name(&self) -> &str {
        "memory.history.search"
    }

    fn tier(&self) -> Tier {
        Tier::Zero
    }

    fn description(&self) -> Option<&str> {
        Some(
            "Full-text search chat history locally or on a configured remote Host. \
             Use it to recall past turns that fell out of working context. NOT for searching source \
             code; use fs.grep for that. \
             Params: query (required), scope (\"session\"|\"project\"|\"host\", default \"session\"; \
             on a remote host without session_id defaults to \"host\"), session_id (optional local \
             UUID or `<host>:<session_id>[/<instance_id>]`), host (optional remote Host alias), \
             limit (int, default 10, max 50). Searching foreign sessions, full host, or remote Hosts \
             requires read_context authorization.",
        )
    }

    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "query": {"type": "string"},
                "scope": {"type": "string", "enum": ["session", "project", "host"], "default": "session"},
                "session_id": {"type": "string", "description": "Optional target Session UUID (or `<host>:<session_id>[/<instance_id>]`)."},
                "host": {"type": "string", "description": "Optional configured remote Host alias from hosts.toml (omit or 'local' for this host)."},
                "limit": {"type": "integer", "default": 10}
            },
            "required": ["query"]
        })
    }

    fn invocation_provenance(
        &self,
        args: &ToolArgs,
        ctx: &ToolCtx,
    ) -> Result<crate::permission::ResourceProvenance, RuntimeError> {
        // Remote host or remote-prefixed session_id always gates on CrossHost + ReadContext.
        let prov = crate::tools::flow_access_gate::provenance_for_session_arg(
            args,
            ctx,
            "session_id",
            &[FlowAction::ReadContext],
        )?;
        if prov.flow_access.is_some() || !prov.risks.is_empty() {
            return Ok(prov);
        }
        // Local host-wide search (`scope: "host"`) requires AllSessions + ReadContext.
        if parse_history_scope(args) == HistoryScope::Host {
            return crate::tools::flow_access_gate::provenance_for_target(
                ctx,
                AccessTarget::AllSessions,
                &[FlowAction::ReadContext],
            );
        }
        Ok(crate::permission::ResourceProvenance::none())
    }

    fn call<'a>(&'a self, args: ToolArgs, ctx: &'a ToolCtx) -> BoxFut<'a, ToolResult> {
        Box::pin(async move {
            let query = required_string(&args, "query")?;
            let explicit_scope = args.named("scope").is_some();
            let scope = parse_history_scope(&args);
            let limit = match args.named("limit") {
                Some(Value::Int(n)) if *n > 0 => (*n as usize).min(50),
                _ => 10,
            };
            let explicit_host = remote_host_arg(&args);
            let raw_sid = args.named("session_id").and_then(|v| match v {
                Value::Str(s) if !s.trim().is_empty() => Some(s.trim()),
                _ => None,
            });

            // --- Remote Host branch (`host.history_search` / `flow.history_search`) ---
            let remote_target = if let Some(raw) = raw_sid {
                parse_remote_handle(raw, explicit_host.as_deref())
                    .map_err(|e| RuntimeError::ToolFailed(format!("memory.history.search: {e:#}")))?
                    .map(|(h, sid, iid)| (h, Some((sid, iid))))
            } else {
                explicit_host.map(|h| (h, None))
            };
            if let Some((host, sid_opt)) = remote_target {
                let (_, remote) = connect_authorized(
                    ctx,
                    &host,
                    &[FlowAction::ReadContext],
                    "memory.history.search",
                )
                .await?;
                let remote_scope = match (scope, sid_opt, explicit_scope) {
                    (HistoryScope::Host, _, _) => RemoteHistoryScope::Host,
                    (_, None, false) => RemoteHistoryScope::Host,
                    (HistoryScope::Project, Some(_), _) => RemoteHistoryScope::Project,
                    (HistoryScope::Session, Some(_), _) => RemoteHistoryScope::Session,
                    (_, None, true) => {
                        return Err(RuntimeError::ToolFailed(
                            "memory.history.search: remote `session` or `project` scope requires `session_id` (or use scope: \"host\")".into(),
                        ));
                    }
                };
                let target_flow = match (remote_scope, sid_opt) {
                    (RemoteHistoryScope::Host, _) => None,
                    (_, Some((sid, maybe_iid))) => {
                        let iid = match maybe_iid {
                            Some(id) => id,
                            None => remote
                                .resolve_default_flow_readonly(sid)
                                .await
                                .map_err(|e| {
                                    RuntimeError::ToolFailed(format!(
                                        "memory.history.search: {e:#}"
                                    ))
                                })?,
                        };
                        Some((sid, iid))
                    }
                    (_, None) => None,
                };
                let result = remote
                    .search_history(&query, remote_scope, target_flow)
                    .await
                    .map_err(|e| RuntimeError::ToolFailed(format!("memory.history.search: {e:#}")))?;
                let total = result.hits.len();
                let hits: Vec<Value> = result
                    .hits
                    .into_iter()
                    .take(limit)
                    .map(|hit| {
                        Value::Struct(vec![
                            ("host".into(), Value::Str(hit.host)),
                            ("session_id".into(), Value::Str(hit.session_id)),
                            ("seq".into(), Value::Int(hit.seq as i64)),
                            ("ts".into(), Value::Str(hit.ts)),
                            ("kind".into(), Value::Str(hit.kind)),
                            ("snippet".into(), Value::Str(hit.snippet)),
                        ])
                    })
                    .collect();
                return Ok(Value::Struct(vec![
                    ("host".into(), Value::Str(host)),
                    ("total".into(), Value::Int(total as i64)),
                    ("hits".into(), Value::List(hits)),
                ]));
            }

            // --- Local persistent FlowStore branch ---
            if let Ok(Some(client)) = ctx.instance_client() {
                if scope == HistoryScope::Host
                    && !client.allows_scope(&AccessTarget::AllSessions, FlowAction::ReadContext)
                {
                    return Err(RuntimeError::ToolFailed(
                        "permission denied: host-wide history search requires read_context authorization".into(),
                    ));
                }
                let target_flow = if let Some(raw) = raw_sid
                    && let Ok(target_sid) = Uuid::parse_str(raw)
                {
                    if target_sid != client.source().session_id.0
                        && !client.allows_scope(
                            &AccessTarget::Session(target_sid),
                            FlowAction::ReadContext,
                        )
                    {
                        return Err(RuntimeError::ToolFailed(format!(
                            "permission denied: read_context on session {target_sid} is not authorized"
                        )));
                    }
                    Some(target_sid)
                } else {
                    None
                };

                let data_hint = ctx.runtime_data_dir.as_deref().or(ctx.data_root.as_deref());
                if let Some(data_dir) = client.resolve_data_dir(data_hint) {
                    let source_flow = client.source().clone();
                    let query_owned = query.clone();
                    let hs_scope = match scope {
                        HistoryScope::Project => crate::history_search::SearchScope::Project,
                        HistoryScope::Session => crate::history_search::SearchScope::Session,
                        HistoryScope::Host => crate::history_search::SearchScope::Catalog,
                    };
                    let persistent = tokio::task::spawn_blocking(move || {
                        let search_flow = match target_flow {
                            Some(sid) => {
                                let read = crate::flow_store::RuntimeStore::inspect_session(
                                    &data_dir, sid,
                                )?;
                                let iid = read
                                    .projection
                                    .default_flow
                                    .or_else(|| read.projection.flows.first().map(|f| f.id.clone()))
                                    .ok_or_else(|| {
                                        std::io::Error::new(
                                            std::io::ErrorKind::NotFound,
                                            format!("session {sid} has no flows"),
                                        )
                                    })?;
                                crate::flow_store::FlowRef {
                                    session_id: sid.into(),
                                    instance_id: iid,
                                }
                            }
                            None => {
                                if crate::flow_store::RuntimeStore::inspect_session(
                                    &data_dir,
                                    source_flow.session_id.0,
                                )
                                .is_err()
                                {
                                    return Ok(None);
                                }
                                source_flow
                            }
                        };
                        crate::history_search::search(
                            &data_dir,
                            &crate::history_search::SearchSource::Instance(search_flow),
                            &crate::history_search::SearchRequest {
                                query: query_owned,
                                scope: hs_scope,
                            },
                            &tokio_util::sync::CancellationToken::new(),
                        )
                        .map(Some)
                    })
                    .await
                    .map_err(|e| RuntimeError::ToolFailed(format!("history.search: {e}")))?
                    .map_err(|e| RuntimeError::ToolFailed(format!("history.search: {e}")))?;

                    if let Some(results) = persistent {
                        let total = results.hits.len();
                        let hits: Vec<Value> = results
                            .hits
                            .into_iter()
                            .take(limit)
                            .map(|hit| {
                                Value::Struct(vec![
                                    ("session_id".into(), Value::Str(hit.session_id)),
                                    ("seq".into(), Value::Int(hit.seq as i64)),
                                    ("ts".into(), Value::Str(hit.ts)),
                                    ("kind".into(), Value::Str(hit.kind)),
                                    ("snippet".into(), Value::Str(hit.snippet)),
                                ])
                            })
                            .collect();
                        return Ok(Value::Struct(vec![
                            ("total".into(), Value::Int(total as i64)),
                            ("hits".into(), Value::List(hits)),
                        ]));
                    }
                }
            }

            // --- Legacy SQLite history_store fallback ---
            let Some(store) = ctx.history_store.clone() else {
                return Err(RuntimeError::ToolFailed(
                    "memory.history.search: no history store on context".into(),
                ));
            };
            let search_scope = match scope {
                HistoryScope::Project | HistoryScope::Host => {
                    crate::history_store::SearchScope::Project
                }
                HistoryScope::Session => crate::history_store::SearchScope::Session,
            };
            let result =
                tokio::task::spawn_blocking(move || store.search(&query, search_scope, limit))
                    .await
                    .map_err(|e| RuntimeError::ToolFailed(format!("history.search: {e}")))??;
            let hits: Vec<Value> = result
                .hits
                .into_iter()
                .map(|hit| {
                    Value::Struct(vec![
                        ("session_id".into(), Value::Str(hit.session_id)),
                        ("seq".into(), Value::Int(hit.seq as i64)),
                        ("ts".into(), Value::Str(hit.ts)),
                        ("kind".into(), Value::Str(hit.kind)),
                        ("snippet".into(), Value::Str(hit.snippet)),
                    ])
                })
                .collect();
            Ok(Value::Struct(vec![
                ("total".into(), Value::Int(result.total as i64)),
                ("hits".into(), Value::List(hits)),
            ]))
        })
    }
}

pub struct MemoryHistoryRead;

impl Tool for MemoryHistoryRead {
    fn name(&self) -> &str {
        "memory.history.read"
    }

    fn tier(&self) -> Tier {
        Tier::Zero
    }

    fn description(&self) -> Option<&str> {
        Some(
            "Paginate through past messages of a session by turn index (local or configured remote \
             Host via `host` or `<host>:<session_id>[/<instance_id>]`). Prefer \
             memory.history.search first to find a hit, then call this for surrounding context. \
             Params: session_id (string, default current session locally), host (optional remote \
             Host alias), offset (1-based index, default 1), limit (int, default 20, max 100), \
             role_filter (comma-separated: user,assistant,tool,system; default all). Reading \
             another session or remote Host requires read_context authorization.",
        )
    }

    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "session_id": {"type": "string", "description": "Session UUID (or `<host>:<session_id>[/<instance_id>]`); defaults to current session locally."},
                "host": {"type": "string", "description": "Optional configured remote Host alias from hosts.toml."},
                "offset": {"type": "integer", "default": 1},
                "limit": {"type": "integer", "default": 20},
                "role_filter": {"type": "string"}
            }
        })
    }

    fn invocation_provenance(
        &self,
        args: &ToolArgs,
        ctx: &ToolCtx,
    ) -> Result<crate::permission::ResourceProvenance, RuntimeError> {
        crate::tools::flow_access_gate::provenance_for_session_arg(
            args,
            ctx,
            "session_id",
            &[FlowAction::ReadContext],
        )
    }

    fn call<'a>(&'a self, args: ToolArgs, ctx: &'a ToolCtx) -> BoxFut<'a, ToolResult> {
        Box::pin(async move {
            let offset = match args.named("offset") {
                Some(Value::Int(n)) if *n >= 1 => *n as usize,
                _ => 1,
            };
            let limit = match args.named("limit") {
                Some(Value::Int(n)) if *n >= 1 => (*n as usize).min(100),
                _ => 20,
            };
            let role_filter = parse_role_filter(&args);

            if let Some(messages) = load_persistent_or_remote_messages(
                &args,
                ctx,
                "memory.history.read",
                role_filter.as_deref(),
            )
            .await?
            {
                let total = messages.len() as u64;
                let offset0 = offset.saturating_sub(1);
                let end = (offset0 + limit).min(messages.len());
                let page_items = if offset0 >= messages.len() {
                    Vec::new()
                } else {
                    messages[offset0..end].to_vec()
                };
                return Ok(format_history_page(page_items, total, offset, limit));
            }

            let session_id = resolve_local_history_session_id(&args, ctx, "memory.history.read")?;
            let Some(store) = ctx.history_store.clone() else {
                return Err(RuntimeError::ToolFailed(
                    "memory.history.read: no history store on context".into(),
                ));
            };
            let query = crate::history_store::HistoryQuery {
                session_id,
                offset,
                limit,
                role_filter,
            };
            let page = tokio::task::spawn_blocking(move || store.read(query))
                .await
                .map_err(|e| RuntimeError::ToolFailed(format!("history.read: {e}")))??;
            Ok(format_history_page(
                page.items,
                page.total,
                page.offset,
                page.limit,
            ))
        })
    }
}

pub struct MemoryHistoryCount;

impl Tool for MemoryHistoryCount {
    fn name(&self) -> &str {
        "memory.history.count"
    }

    fn tier(&self) -> Tier {
        Tier::Zero
    }

    fn description(&self) -> Option<&str> {
        Some(
            "Return the total message count for a session (local or configured remote Host via \
             `host` or `<host>:<session_id>[/<instance_id>]`). Lightweight — use this to check \
             how many messages exist before paginating with memory.history.read. \
             Params: session_id (string, default current session locally), host (optional remote \
             Host alias), role_filter (comma-separated: user,assistant,tool,system; default all). \
             Counting another session or remote Host requires read_context authorization.",
        )
    }

    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "session_id": {"type": "string", "description": "Session UUID (or `<host>:<session_id>[/<instance_id>]`); defaults to current session locally."},
                "host": {"type": "string", "description": "Optional configured remote Host alias from hosts.toml."},
                "role_filter": {"type": "string"}
            }
        })
    }

    fn invocation_provenance(
        &self,
        args: &ToolArgs,
        ctx: &ToolCtx,
    ) -> Result<crate::permission::ResourceProvenance, RuntimeError> {
        crate::tools::flow_access_gate::provenance_for_session_arg(
            args,
            ctx,
            "session_id",
            &[FlowAction::ReadContext],
        )
    }

    fn call<'a>(&'a self, args: ToolArgs, ctx: &'a ToolCtx) -> BoxFut<'a, ToolResult> {
        Box::pin(async move {
            let role_filter = parse_role_filter(&args);

            if let Some(messages) = load_persistent_or_remote_messages(
                &args,
                ctx,
                "memory.history.count",
                role_filter.as_deref(),
            )
            .await?
            {
                return Ok(Value::Int(messages.len() as i64));
            }

            let session_id = resolve_local_history_session_id(&args, ctx, "memory.history.count")?;
            let Some(store) = ctx.history_store.clone() else {
                return Err(RuntimeError::ToolFailed(
                    "memory.history.count: no history store on context".into(),
                ));
            };
            let total = tokio::task::spawn_blocking(move || {
                let role_refs: Option<Vec<&str>> = role_filter
                    .as_ref()
                    .map(|rs| rs.iter().map(|s| s.as_str()).collect());
                store.count(&session_id, role_refs.as_deref())
            })
            .await
            .map_err(|e| RuntimeError::ToolFailed(format!("history.count: {e}")))??;
            Ok(Value::Int(total as i64))
        })
    }
}
