//! Unified remote handle/host argument parsing and deterministic UUID derivation helpers.

use anyhow::{Context, Result};
use uuid::Uuid;

use crate::{error::RuntimeError, flow_store::inbox::DeliveryMode, tool::ToolArgs, value::Value};

use super::config::{LOCAL_ALIAS, is_valid_host_alias};

/// Extract an optional non-local `host` argument from tool args.
pub(crate) fn remote_host_arg(args: &ToolArgs) -> Option<String> {
    args.named("host").and_then(|v| match v {
        Value::Str(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() || trimmed.eq_ignore_ascii_case(LOCAL_ALIAS) {
                None
            } else {
                Some(trimmed.to_owned())
            }
        }
        _ => None,
    })
}

/// Parse an explicit `host` or a `host:session_id[/instance_id]` remote handle.
/// Returns `None` for purely local handles (e.g. UUID or `UUID/UUID`).
pub fn parse_remote_handle(
    raw_handle: &str,
    explicit_host: Option<&str>,
) -> Result<Option<(String, Uuid, Option<Uuid>)>> {
    let trimmed = raw_handle.trim();
    if let Some(host) = explicit_host.map(str::trim).filter(|h| !h.is_empty()) {
        if host.eq_ignore_ascii_case(LOCAL_ALIAS) {
            return Ok(None);
        }
        let body = trimmed.strip_prefix(&format!("{host}:")).unwrap_or(trimmed);
        let (sid, iid) = parse_session_flow_pair(body)?;
        return Ok(Some((host.to_owned(), sid, iid)));
    }
    let Some((prefix, rest)) = trimmed.split_once(':') else {
        return Ok(None);
    };
    let host = prefix.trim();
    if host.is_empty() || host.eq_ignore_ascii_case(LOCAL_ALIAS) {
        return Ok(None);
    }
    if !is_valid_host_alias(host) {
        return Ok(None);
    }
    let (sid, iid) = parse_session_flow_pair(rest.trim())?;
    Ok(Some((host.to_owned(), sid, iid)))
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RemoteWatchTargetSpec {
    Flow {
        session_id: Uuid,
        instance_id: Option<Uuid>,
    },
    Terminal {
        session_id: Uuid,
        instance_id: Option<Uuid>,
        terminal_selector: Option<String>,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ParsedRemoteWatchHandle {
    pub host: String,
    pub target: RemoteWatchTargetSpec,
}

/// Parse a remote `watch` handle supporting:
/// - `<host>:<session_id>[/<instance_id>]` (Flow or Terminal when `source == Some("terminal")` / `terminal_id`)
/// - `<host>:<session_id>[/<instance_id>]/term[/<task_id_or_label>]`
pub fn parse_remote_watch_handle(
    raw_handle: &str,
    explicit_host: Option<&str>,
    source_override: Option<&str>,
    terminal_id_override: Option<&str>,
) -> Result<Option<ParsedRemoteWatchHandle>> {
    let trimmed = raw_handle.trim();
    let (host, body) = if let Some(h) = explicit_host.map(str::trim).filter(|h| !h.is_empty()) {
        if h.eq_ignore_ascii_case(LOCAL_ALIAS) {
            return Ok(None);
        }
        let stripped = trimmed.strip_prefix(&format!("{h}:")).unwrap_or(trimmed);
        (h.to_owned(), stripped.trim())
    } else {
        let Some((prefix, rest)) = trimmed.split_once(':') else {
            return Ok(None);
        };
        let h = prefix.trim();
        if h.is_empty() || h.eq_ignore_ascii_case(LOCAL_ALIAS) || !is_valid_host_alias(h) {
            return Ok(None);
        }
        (h.to_owned(), rest.trim())
    };

    let (flow_part, inline_term) = if let Some((left, right)) = body.split_once("/term/") {
        (left, Some(Some(right.trim().to_owned())))
    } else if let Some(left) = body.strip_suffix("/term") {
        (left, Some(None))
    } else {
        (body, None)
    };
    let (session_id, instance_id) = parse_session_flow_pair(flow_part)?;
    let wants_terminal = inline_term.is_some()
        || terminal_id_override.is_some_and(|s| !s.trim().is_empty())
        || source_override.is_some_and(|s| s.eq_ignore_ascii_case("terminal"));

    let target = if wants_terminal {
        let selector = terminal_id_override
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .or_else(|| inline_term.flatten().filter(|s| !s.is_empty()));
        RemoteWatchTargetSpec::Terminal {
            session_id,
            instance_id,
            terminal_selector: selector,
        }
    } else {
        RemoteWatchTargetSpec::Flow {
            session_id,
            instance_id,
        }
    };
    Ok(Some(ParsedRemoteWatchHandle { host, target }))
}

fn parse_session_flow_pair(raw: &str) -> Result<(Uuid, Option<Uuid>)> {
    match raw.split_once('/') {
        Some((sid, iid)) => Ok((
            Uuid::parse_str(sid.trim()).with_context(|| format!("invalid session UUID `{sid}`"))?,
            Some(
                Uuid::parse_str(iid.trim())
                    .with_context(|| format!("invalid flow instance UUID `{iid}`"))?,
            ),
        )),
        None => Ok((
            Uuid::parse_str(raw.trim()).with_context(|| format!("invalid session UUID `{raw}`"))?,
            None,
        )),
    }
}

/// Derive a deterministic v5-shaped UUID from a domain tag and arbitrary input slices.
pub(crate) fn derive_deterministic_uuid(domain_tag: &[u8], parts: &[&[u8]]) -> Uuid {
    let mut hasher = blake3::Hasher::new();
    hasher.update(domain_tag);
    for part in parts {
        hasher.update(part);
    }
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&hasher.finalize().as_bytes()[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x50;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Uuid::from_bytes(bytes)
}

/// Parse optional `"delivery"` argument (`"at_boundary"` or `"next_turn"`).
pub(crate) fn parse_delivery_mode(
    args: &ToolArgs,
    default: DeliveryMode,
    tool_prefix: &str,
) -> Result<DeliveryMode, RuntimeError> {
    match args.named("delivery") {
        None => Ok(default),
        Some(Value::Str(mode)) if mode == "at_boundary" => Ok(DeliveryMode::AtBoundary),
        Some(Value::Str(mode)) if mode == "next_turn" => Ok(DeliveryMode::NextTurn),
        _ => Err(RuntimeError::ToolFailed(format!(
            "{tool_prefix}: delivery must be at_boundary or next_turn"
        ))),
    }
}

/// Parse optional `"request_id"` UUID argument (or synthesize a fresh v7 UUID).
pub(crate) fn parse_request_id(args: &ToolArgs, tool_prefix: &str) -> Result<Uuid, RuntimeError> {
    match args.named("request_id") {
        None => Ok(Uuid::now_v7()),
        Some(Value::Str(raw)) => Uuid::parse_str(raw.trim()).map_err(|_| {
            RuntimeError::ToolFailed(format!("{tool_prefix}: request_id must be a valid UUID"))
        }),
        _ => Err(RuntimeError::ToolFailed(format!(
            "{tool_prefix}: request_id must be a UUID string"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_remote_handle_distinguishes_local_and_remote() {
        let sid = Uuid::now_v7();
        let iid = Uuid::now_v7();
        assert_eq!(
            parse_remote_handle(&format!("{sid}/{iid}"), None).unwrap(),
            None
        );
        assert_eq!(
            parse_remote_handle(&format!("comp:{sid}/{iid}"), None).unwrap(),
            Some(("comp".into(), sid, Some(iid)))
        );
        assert_eq!(
            parse_remote_handle(&format!("{sid}"), Some("comp")).unwrap(),
            Some(("comp".into(), sid, None))
        );
        assert_eq!(
            parse_remote_handle(&format!("{sid}/{iid}"), Some("local")).unwrap(),
            None
        );
    }

    #[test]
    fn deterministic_uuid_is_stable_and_v5_shaped() {
        let req = Uuid::now_v7();
        let a = derive_deterministic_uuid(b"test:tag:", &[req.as_bytes()]);
        let b = derive_deterministic_uuid(b"test:tag:", &[req.as_bytes()]);
        assert_eq!(a, b);
        assert_eq!(a.get_version_num(), 5);
    }
}
