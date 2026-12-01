use crate::value::AtmanPayload;
use std::path::{Path, PathBuf};

use crate::stream::StreamFrame;
use crate::tool::{ApprovalLevel, BoxFut, Tier, Tool, ToolArgs, ToolCtx, ToolResult};
use crate::tool_schedule::{AccessMode, ResourceAccess, ResourceKey, SchedulingClaims};
use crate::value::Value;
use crate::{editor_resources::EditorResources, error::RuntimeError};

pub struct FsRead;

impl Tool for FsRead {
    fn name(&self) -> &str {
        "fs.read"
    }

    fn tier(&self) -> Tier {
        Tier::Zero
    }

    fn description(&self) -> Option<&str> {
        Some(
            "Read a UTF-8 text file. Use `offset` (1-indexed) + `limit` to fetch a slice of a large \
             file. Alternatively pass `anchor` (literal substring) to jump to the first line \
             containing it and return `context` lines on each side (default 5). Explicit \
             offset/limit take precedence over anchor.",
        )
    }

    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "path": {"type": "string"},
                "offset": {"type": "integer", "description": "1-indexed start line."},
                "limit": {"type": "integer", "description": "Maximum lines to return."},
                "anchor": {"type": "string", "description": "Literal substring; when set, defaults offset to the matched line."},
                "context": {"type": "integer", "description": "Lines around the anchor (default 5)."}
            },
            "required": ["path"]
        })
    }

    fn scheduling_claims(
        &self,
        args: &ToolArgs,
        ctx: &ToolCtx,
    ) -> Result<SchedulingClaims, RuntimeError> {
        path_scheduling_claim(args, ctx, AccessMode::Read)
    }

    fn invocation_provenance(
        &self,
        args: &ToolArgs,
        ctx: &ToolCtx,
    ) -> Result<crate::permission::ResourceProvenance, RuntimeError> {
        crate::permission::ResourceProvenance::for_ctx(ctx)
            .with_path(ctx, &extract_path(args, "path", 0)?)
    }

    fn call<'a>(&'a self, args: ToolArgs, ctx: &'a ToolCtx) -> BoxFut<'a, ToolResult> {
        Box::pin(async move {
            let path = ctx.resolve_path(&extract_path(&args, "path", 0)?)?;
            let mut offset = extract_optional_int(&args, "offset")?;
            let mut limit = extract_optional_int(&args, "limit")?;
            let anchor = match args.named("anchor") {
                Some(Value::Str(s)) if !s.is_empty() => Some(s.clone()),
                Some(Value::Unit) | None => None,
                Some(other) => {
                    return Err(RuntimeError::TypeMismatch {
                        expected: "string anchor".into(),
                        actual: other.kind_name().into(),
                    });
                }
            };
            let context: usize = match args.named("context") {
                Some(Value::Int(n)) if *n >= 0 => (*n as usize).min(200),
                _ => 5,
            };
            let content = read_text(&path, ctx.editor_resources.as_deref(), self.name()).await?;
            let canonical = canonicalize_or_owned(&path);
            ctx.note_read(&canonical);
            let anchor_line = if let Some(needle) = anchor.as_deref() {
                let mut hit: Option<usize> = None;
                for (idx, line) in content.split_inclusive('\n').enumerate() {
                    if line.contains(needle) {
                        hit = Some(idx + 1);
                        break;
                    }
                }
                match hit {
                    Some(l) => Some(l),
                    None => {
                        return Err(RuntimeError::ToolFailed(format!(
                            "fs.read({}): anchor `{needle}` not found",
                            path.display()
                        )));
                    }
                }
            } else {
                None
            };
            if let Some(anchor_line) = anchor_line {
                if offset.is_none() {
                    offset = Some((anchor_line.saturating_sub(context).max(1)) as i64);
                }
                if limit.is_none() {
                    limit = Some((context * 2 + 1) as i64);
                }
            }
            if offset.is_none() && limit.is_none() {
                let budget = ctx.tool_output_budget;
                let bounded = crate::tools::tool_output::bounded_text_prefix(&content, budget);
                if bounded == content.len() {
                    return Ok(Value::Str(content));
                }
                return truncated_read_value(&content[..bounded], &content, bounded, ctx);
            }
            let start_line = offset.unwrap_or(1).max(1) as usize;
            let total_lines = content.split_inclusive('\n').count();
            let out = slice_lines(&content, offset, limit, &path);
            if start_line.saturating_sub(1) >= total_lines {
                return Ok(Value::Str(out));
            }
            let bounded =
                crate::tools::tool_output::bounded_text_prefix(&out, ctx.tool_output_budget);
            if bounded == out.len() {
                return Ok(Value::Str(out));
            }
            let body_end = absolute_byte_at(&content, start_line, 0).saturating_add(
                bounded.saturating_sub(out.find('\n').map_or(0, |index| index + 1)),
            );
            truncated_read_value(&out[..bounded], &content, body_end, ctx)
        })
    }
}

async fn read_text(
    path: &Path,
    editor: Option<&dyn EditorResources>,
    operation: &str,
) -> Result<String, RuntimeError> {
    if let Some(editor) = editor
        && let Some(content) = editor.read_text(path).await?
    {
        return Ok(content);
    }
    tokio::fs::read_to_string(path).await.map_err(|error| {
        RuntimeError::ToolFailed(format!("{operation}({}): {error}", path.display()))
    })
}

fn editor_writer<'a>(ctx: &'a ToolCtx, path: &Path) -> Option<&'a dyn EditorResources> {
    ctx.editor_resources
        .as_deref()
        .filter(|editor| editor.can_write_text(path))
}

async fn write_text(
    path: &Path,
    content: &str,
    editor: Option<&dyn EditorResources>,
    operation: &str,
) -> Result<(), RuntimeError> {
    if let Some(editor) = editor {
        if crate::fs_access::canonicalize_stable(path) == path
            && editor.write_text(path, content).await?
        {
            return Ok(());
        }
        return Err(RuntimeError::ToolFailed(format!(
            "{operation}({}): editor target changed",
            path.display()
        )));
    }
    tokio::fs::write(path, content.as_bytes())
        .await
        .map_err(|error| {
            RuntimeError::ToolFailed(format!(
                "{operation}({}): write failed: {error}",
                path.display()
            ))
        })
}

fn truncated_read_value(
    head: &str,
    full: &str,
    next_offset: usize,
    ctx: &ToolCtx,
) -> Result<Value, RuntimeError> {
    let output_id = ctx
        .output_store
        .as_deref()
        .and_then(|store| store.register("fs_read", full))
        .ok_or_else(|| {
            RuntimeError::ToolFailed(
                "fs.read: output exceeded budget, but no output_id is available for output.read"
                    .into(),
            )
        })?;
    Ok(Value::Struct(vec![
        ("content".into(), Value::Str(head.to_string())),
        ("truncated".into(), Value::Bool(true)),
        (
            "total_lines".into(),
            Value::Int(full.split_inclusive('\n').count() as i64),
        ),
        ("total_bytes".into(), Value::Int(full.len() as i64)),
        ("output_id".into(), Value::Str(output_id)),
        (
            "next".into(),
            Value::Struct(vec![
                ("mode".into(), Value::Str("bytes".into())),
                ("offset".into(), Value::Int(next_offset as i64)),
                ("has_more".into(), Value::Bool(next_offset < full.len())),
            ]),
        ),
    ]))
}

fn canonicalize_or_owned(path: &std::path::Path) -> std::path::PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn absolute_byte_at(content: &str, line: usize, byte_in_line: usize) -> usize {
    let lines: Vec<&str> = content.split_inclusive('\n').collect();
    let index = line.saturating_sub(1).min(lines.len());
    lines[..index].iter().map(|line| line.len()).sum::<usize>() + byte_in_line
}

fn slice_lines(
    content: &str,
    offset: Option<i64>,
    limit: Option<i64>,
    path: &std::path::Path,
) -> String {
    let lines: Vec<&str> = content.split_inclusive('\n').collect();
    let total = lines.len();
    let start_line = offset.unwrap_or(1).max(1) as usize;
    let start_idx = start_line.saturating_sub(1);
    if start_idx >= total {
        return format!(
            "[fs.read({}): offset={start_line} exceeds file length {total}. File has {total} line(s).]",
            path.display()
        );
    }
    let take = match limit {
        Some(n) if n > 0 => n as usize,
        _ => total.saturating_sub(start_idx),
    };
    let end_idx = (start_idx + take).min(total);
    let body: String = lines[start_idx..end_idx].concat();
    let end_line = end_idx;
    format!(
        "[fs.read({}): lines {start_line}-{end_line} of {total}]\n{body}",
        path.display()
    )
}

fn extract_optional_int(args: &ToolArgs, name: &str) -> Result<Option<i64>, RuntimeError> {
    match args.named(name) {
        None => Ok(None),
        Some(Value::Int(n)) => Ok(Some(*n)),
        Some(other) => Err(RuntimeError::TypeMismatch {
            expected: "integer".into(),
            actual: other.kind_name().into(),
        }),
    }
}

fn extract_optional_positive_usize(
    args: &ToolArgs,
    name: &str,
) -> Result<Option<usize>, RuntimeError> {
    match args.named(name) {
        None | Some(Value::Unit) => Ok(None),
        Some(Value::Int(n)) if *n > 0 => Ok(Some(*n as usize)),
        Some(Value::Int(_)) => Err(RuntimeError::TypeMismatch {
            expected: format!("positive integer {name}"),
            actual: "non-positive integer".into(),
        }),
        Some(other) => Err(RuntimeError::TypeMismatch {
            expected: format!("positive integer {name}"),
            actual: other.kind_name().into(),
        }),
    }
}

pub struct FsWrite;

impl Tool for FsWrite {
    fn name(&self) -> &str {
        "fs.write"
    }

    fn tier(&self) -> Tier {
        Tier::Two
    }

    fn approval_level(&self, args: &ToolArgs, ctx: &ToolCtx) -> ApprovalLevel {
        workspace_approval_level(args, ctx, ApprovalLevel::from_tier(self.tier()))
    }

    fn description(&self) -> Option<&str> {
        Some(
            "Create a new file or rewrite an existing one from scratch. \
             Provide BOTH `path` and `content` — never emit an empty {} input. \
             \
             PREFER fs.edit INSTEAD when: (a) the file already exists and you \
             only want to change part of it, (b) the file is longer than ~200 \
             lines, or (c) the intended content would exceed 4KB. Repeatedly \
             regenerating a large file via fs.write tends to fail — use \
             fs.read + fs.edit to apply targeted str_replace edits. \
             \
             Example (new file): \
             {\"path\":\"index.html\",\"content\":\"<html>...</html>\"}",
        )
    }

    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "Target file path."},
                "content": {"type": "string", "description": "UTF-8 text to write."}
            },
            "required": ["path", "content"]
        })
    }

    fn scheduling_claims(
        &self,
        args: &ToolArgs,
        ctx: &ToolCtx,
    ) -> Result<SchedulingClaims, RuntimeError> {
        path_scheduling_claim(args, ctx, AccessMode::Write)
    }

    fn invocation_provenance(
        &self,
        args: &ToolArgs,
        ctx: &ToolCtx,
    ) -> Result<crate::permission::ResourceProvenance, RuntimeError> {
        Ok(crate::permission::ResourceProvenance::for_ctx(ctx)
            .with_path(ctx, &extract_path(args, "path", 0)?)?
            .with_risk(crate::trust::RiskKind::FilesystemWrite))
    }

    fn call<'a>(&'a self, args: ToolArgs, ctx: &'a ToolCtx) -> BoxFut<'a, ToolResult> {
        Box::pin(async move {
            let path = ctx
                .resolve_path_with_origin(&extract_path(&args, "path", 0)?)?
                .path;
            let content = extract_string(&args, "content", 1)?;
            let approved = crate::fs_access::authorize_write(ctx, &path, "fs.write", true).await?;
            let editor = editor_writer(ctx, &path);
            let old_content = read_text(&path, editor, self.name()).await.ok();
            write_text(&path, &content, editor, self.name()).await?;
            crate::activity::emit_file_edit_applied(
                ctx,
                self.name(),
                &path,
                old_content.as_deref().unwrap_or_default(),
                &content,
            );
            let canonical = canonicalize_or_owned(&path);
            ctx.note_read(&canonical);
            let path_str = path.display().to_string();
            let diff_patch = unified_diff_preview(
                &path_str,
                old_content.as_deref().unwrap_or_default(),
                &content,
            );
            if let Some(tx) = &ctx.stream_tx {
                let _ = tx.send(StreamFrame::DiffPreview {
                    title: path_str,
                    tool_use_id: ctx.tool_use_id.clone(),
                    old_content: None,
                    new_content: None,
                    unified_diff: Some(diff_patch.clone()),
                    run_id: ctx.flow_run_id.as_ref().map(|r| r.0.to_string()),
                });
            }
            Ok(Value::Struct(vec![
                ("path".into(), Value::Host(AtmanPayload::Path(path))),
                (
                    "approval".into(),
                    Value::Str(if approved { "approved" } else { "auto" }.into()),
                ),
                ("diff".into(), Value::Str(diff_patch)),
            ]))
        })
    }
}

fn extract_string(args: &ToolArgs, name: &str, pos: usize) -> Result<String, RuntimeError> {
    let value = match args.named(name) {
        Some(v) => v,
        None => args.positional(pos)?,
    };
    match value {
        Value::Str(s) => Ok(s.clone()),
        other => Err(RuntimeError::TypeMismatch {
            expected: "string".into(),
            actual: other.kind_name().into(),
        }),
    }
}

pub struct FsEdit;

impl Tool for FsEdit {
    fn name(&self) -> &str {
        "fs.edit"
    }

    fn tier(&self) -> Tier {
        Tier::Two
    }

    fn approval_level(&self, args: &ToolArgs, ctx: &ToolCtx) -> ApprovalLevel {
        workspace_approval_level(args, ctx, ApprovalLevel::from_tier(self.tier()))
    }

    fn description(&self) -> Option<&str> {
        Some(
            "Replace an exact text snippet in a file. Preferred over fs.write for changing part of \
             an existing file. `old_string` is literal, with LF and CRLF treated as equivalent. \
             When editing a known location, pass its `start_line` (1-based, from fs.read). \
             If text repeats on that line, include longer context until there is one match. \
             Use `replace_all: true` only when every selected occurrence should change. \
             Example: {\"path\":\"a.rs\",\"old_string\":\"fn foo() {}\",\"new_string\":\"fn foo() { println!(\\\"hi\\\"); }\"}",
        )
    }

    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "Target file path."},
                "old_string": {"type": "string", "description": "Literal text to find, including indentation. LF and CRLF match equivalently."},
                "new_string": {"type": "string", "description": "Replacement text. May be empty to delete."},
                "start_line": {"type": "integer", "minimum": 1, "description": "Require old_string to start on this 1-based line."},
                "replace_all": {"type": "boolean", "description": "Replace every occurrence. Default false (unique match required)."}
            },
            "required": ["path", "old_string", "new_string"]
        })
    }

    fn scheduling_claims(
        &self,
        args: &ToolArgs,
        ctx: &ToolCtx,
    ) -> Result<SchedulingClaims, RuntimeError> {
        path_scheduling_claim(args, ctx, AccessMode::Write)
    }

    fn invocation_provenance(
        &self,
        args: &ToolArgs,
        ctx: &ToolCtx,
    ) -> Result<crate::permission::ResourceProvenance, RuntimeError> {
        Ok(crate::permission::ResourceProvenance::for_ctx(ctx)
            .with_path(ctx, &extract_path(args, "path", 0)?)?
            .with_risk(crate::trust::RiskKind::FilesystemWrite))
    }

    fn preview_call<'a>(
        &'a self,
        args: &'a ToolArgs,
        ctx: &'a ToolCtx,
    ) -> BoxFut<'a, Option<String>> {
        Box::pin(async move {
            let path = ctx
                .resolve_path(&extract_path(args, "path", 0).ok()?)
                .ok()?;
            let old_string = extract_string(args, "old_string", 1).ok()?;
            let new_string = extract_string(args, "new_string", 2).ok()?;
            let start_line = extract_optional_positive_usize(args, "start_line").ok()?;
            let replace_all = matches!(args.named("replace_all"), Some(Value::Bool(true)));
            let content = read_text(&path, editor_writer(ctx, &path), self.name())
                .await
                .ok()?;
            let edit =
                plan_text_edit(&content, &old_string, &new_string, start_line, replace_all).ok()?;
            Some(unified_diff_preview(
                &path.display().to_string(),
                &content,
                &edit.updated,
            ))
        })
    }

    fn call<'a>(&'a self, args: ToolArgs, ctx: &'a ToolCtx) -> BoxFut<'a, ToolResult> {
        Box::pin(async move {
            let path = ctx
                .resolve_path_with_origin(&extract_path(&args, "path", 0)?)?
                .path;
            let old_string = extract_string(&args, "old_string", 1)?;
            let new_string = extract_string(&args, "new_string", 2)?;
            let start_line = extract_optional_positive_usize(&args, "start_line")?;
            let replace_all = matches!(args.named("replace_all"), Some(Value::Bool(true)));
            let approved = crate::fs_access::authorize_write(ctx, &path, "fs.edit", true).await?;
            let canonical = canonicalize_or_owned(&path);
            if ctx.read_files.is_some() && !ctx.has_read(&canonical) {
                return Err(RuntimeError::ToolFailed(format!(
                    "fs.edit({}): file has not been read in this session. Call fs.read({}) first so the model works on current content.",
                    path.display(),
                    path.display()
                )));
            }
            let editor = editor_writer(ctx, &path);
            let content = read_text(&path, editor, self.name()).await?;
            let PlannedTextEdit {
                updated,
                replaced,
                first_line,
            } = plan_text_edit(&content, &old_string, &new_string, start_line, replace_all)
                .map_err(|reason| {
                    RuntimeError::ToolFailed(format!("fs.edit({}): {reason}", path.display()))
                })?;
            write_text(&path, &updated, editor, self.name()).await?;
            crate::activity::emit_file_edit_applied(ctx, self.name(), &path, &content, &updated);
            let path_str = path.display().to_string();
            let diff_patch = unified_diff_preview(&path_str, &content, &updated);
            if let Some(tx) = &ctx.stream_tx {
                let _ = tx.send(StreamFrame::DiffPreview {
                    title: path_str,
                    tool_use_id: ctx.tool_use_id.clone(),
                    old_content: None,
                    new_content: None,
                    unified_diff: Some(diff_patch.clone()),
                    run_id: ctx.flow_run_id.as_ref().map(|r| r.0.to_string()),
                });
            }
            Ok(Value::Struct(vec![
                (
                    "summary".into(),
                    Value::Str(format!(
                        "[fs.edit({}): replaced {replaced} occurrence(s), first at line {first_line}]",
                        path.display()
                    )),
                ),
                (
                    "approval".into(),
                    Value::Str(if approved { "approved" } else { "auto" }.into()),
                ),
                ("path".into(), Value::Str(path.display().to_string())),
                ("diff".into(), Value::Str(diff_patch)),
            ]))
        })
    }
}

pub(crate) fn unified_diff_preview(path: &str, before: &str, after: &str) -> String {
    use similar::{ChangeTag, TextDiff};
    let diff = TextDiff::from_lines(before, after);
    let mut out = format!("--- {path}\n+++ {path}\n");
    for (shown, hunk) in diff
        .unified_diff()
        .context_radius(3)
        .iter_hunks()
        .enumerate()
    {
        if shown >= 4 {
            out.push_str("... (truncated) ...\n");
            break;
        }
        out.push_str(&hunk.header().to_string());
        out.push('\n');
        for change in hunk.iter_changes() {
            let sign = match change.tag() {
                ChangeTag::Delete => '-',
                ChangeTag::Insert => '+',
                ChangeTag::Equal => ' ',
            };
            let line = change.value();
            let trimmed = line.strip_suffix('\n').unwrap_or(line);
            out.push(sign);
            out.push_str(trimmed);
            out.push('\n');
        }
    }
    if out.chars().count() > 4000 {
        let head: String = out.chars().take(4000).collect();
        format!("{head}\n... (preview truncated at 4000 chars) ...")
    } else {
        out
    }
}

struct PlannedTextEdit {
    updated: String,
    replaced: usize,
    first_line: usize,
}

struct TextMatch {
    range: std::ops::Range<usize>,
    line: usize,
    line_start: usize,
}

fn plan_text_edit(
    content: &str,
    old: &str,
    new: &str,
    start_line: Option<usize>,
    replace_all: bool,
) -> Result<PlannedTextEdit, String> {
    if old.is_empty() {
        return Err("old_string is empty — refusing to insert at every byte boundary".into());
    }
    let old_lf = old.replace("\r\n", "\n");
    let new_lf = new.replace("\r\n", "\n");
    if old_lf == new_lf {
        return Err("old_string equals new_string — edit would be a no-op".into());
    }

    // Each recorded LF position represents one removed CR in the original file.
    let mut crlf_positions = Vec::new();
    let normalized = if content.contains("\r\n") {
        let mut last = 0;
        let mut text = String::with_capacity(content.len());
        for (cr, _) in content.match_indices("\r\n") {
            text.push_str(&content[last..cr]);
            crlf_positions.push(text.len());
            text.push('\n');
            last = cr + 2;
        }
        text.push_str(&content[last..]);
        std::borrow::Cow::Owned(text)
    } else {
        std::borrow::Cow::Borrowed(content)
    };
    let raw_index = |offset| offset + crlf_positions.partition_point(|&lf| lf < offset);

    let mut line = 1;
    let mut line_start = 0;
    let mut previous = 0;
    let mut hits = Vec::new();
    for (offset, _) in normalized.match_indices(old_lf.as_str()) {
        let intervening = &normalized[previous..offset];
        line += intervening.bytes().filter(|&byte| byte == b'\n').count();
        if let Some(lf) = intervening.rfind('\n') {
            line_start = previous + lf + 1;
        }
        previous = offset;
        if start_line.is_none_or(|wanted| line == wanted) {
            hits.push(TextMatch {
                range: raw_index(offset)..raw_index(offset + old_lf.len()),
                line,
                line_start: raw_index(line_start),
            });
        }
    }

    let Some(first) = hits.first() else {
        let snippet: String = old.chars().take(60).collect();
        let hint = similar_line_hint(content, old);
        let scope = start_line.map_or_else(String::new, |n| format!(" starting on line {n}"));
        return Err(format!(
            "old_string not found{scope}. First 60 chars searched: {snippet:?}. {hint}"
        ));
    };
    if !replace_all && hits.len() > 1 {
        let sample: Vec<_> = hits
            .iter()
            .take(5)
            .map(|hit| {
                let column = content[hit.line_start..hit.range.start].chars().count() + 1;
                format!("line {}, column {column}", hit.line)
            })
            .collect();
        return Err(format!(
            "old_string matches {} times ({}). Pass start_line for a unique line or include longer exact context if matches share a line. Use replace_all=true only if every selected match should change.",
            hits.len(),
            sample.join("; "),
        ));
    }

    let mut updated = String::with_capacity(content.len());
    let mut cursor = 0;
    for hit in &hits {
        updated.push_str(&content[cursor..hit.range.start]);
        if new_lf.contains('\n') {
            push_local_line_endings(&mut updated, content, &hit.range, &new_lf);
        } else {
            updated.push_str(&new_lf);
        }
        cursor = hit.range.end;
    }
    updated.push_str(&content[cursor..]);
    Ok(PlannedTextEdit {
        updated,
        replaced: hits.len(),
        first_line: first.line,
    })
}

fn push_local_line_endings(
    updated: &mut String,
    content: &str,
    range: &std::ops::Range<usize>,
    replacement: &str,
) {
    fn ending_at(content: &str, lf: usize) -> &'static str {
        if lf > 0 && content.as_bytes()[lf - 1] == b'\r' {
            "\r\n"
        } else {
            "\n"
        }
    }

    let mut original_endings = content[range.clone()]
        .match_indices('\n')
        .map(|(offset, _)| ending_at(content, range.start + offset));
    let mut ending = original_endings.next().unwrap_or_else(|| {
        content[range.end..]
            .find('\n')
            .map(|lf| range.end + lf)
            .or_else(|| content[..range.start].rfind('\n'))
            .map_or("\n", |lf| ending_at(content, lf))
    });
    for part in replacement.split_inclusive('\n') {
        if let Some(line) = part.strip_suffix('\n') {
            updated.push_str(line);
            updated.push_str(ending);
            ending = original_endings.next().unwrap_or(ending);
        } else {
            updated.push_str(part);
        }
    }
}

fn similar_line_hint(content: &str, needle: &str) -> String {
    let first_needle_line = needle.lines().next().unwrap_or("").trim();
    if first_needle_line.is_empty() {
        return "No similar lines to suggest.".into();
    }
    let needle_tokens: Vec<&str> = first_needle_line
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|t| !t.is_empty())
        .collect();
    if needle_tokens.is_empty() {
        return "No similar lines to suggest.".into();
    }
    let mut scored: Vec<(usize, usize, &str)> = Vec::new();
    for (i, line) in content.lines().enumerate() {
        let mut hits = 0usize;
        for tok in &needle_tokens {
            if line.contains(tok) {
                hits += 1;
            }
        }
        if hits > 0 {
            scored.push((hits, i + 1, line));
        }
    }
    scored.sort_by_key(|x| std::cmp::Reverse(x.0));
    scored.truncate(3);
    if scored.is_empty() {
        "No similar lines found — perhaps whitespace differs or the file was already edited.".into()
    } else {
        let joined = scored
            .iter()
            .map(|(_, n, l)| format!("  line {n}: {}", l.trim_end()))
            .collect::<Vec<_>>()
            .join("\n");
        format!("Similar lines in file:\n{joined}")
    }
}

pub struct FsList;

impl Tool for FsList {
    fn name(&self) -> &str {
        "fs.list"
    }

    fn tier(&self) -> Tier {
        Tier::Zero
    }

    fn description(&self) -> Option<&str> {
        Some("List a directory. Returns a sorted list of entry paths.")
    }

    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "Directory path to list."}
            },
            "required": ["path"]
        })
    }

    fn scheduling_claims(
        &self,
        args: &ToolArgs,
        ctx: &ToolCtx,
    ) -> Result<SchedulingClaims, RuntimeError> {
        path_scheduling_claim(args, ctx, AccessMode::Read)
    }

    fn invocation_provenance(
        &self,
        args: &ToolArgs,
        ctx: &ToolCtx,
    ) -> Result<crate::permission::ResourceProvenance, RuntimeError> {
        crate::permission::ResourceProvenance::for_ctx(ctx)
            .with_path(ctx, &extract_path(args, "path", 0)?)
    }

    fn call<'a>(&'a self, args: ToolArgs, ctx: &'a ToolCtx) -> BoxFut<'a, ToolResult> {
        Box::pin(async move {
            let path = ctx.resolve_path(&extract_path(&args, "path", 0)?)?;
            let mut rd = tokio::fs::read_dir(&path).await.map_err(|e| {
                RuntimeError::ToolFailed(format!("fs.list({}): {e}", path.display()))
            })?;
            let mut entries = Vec::new();
            while let Some(entry) = rd
                .next_entry()
                .await
                .map_err(|e| RuntimeError::ToolFailed(format!("fs.list next_entry: {e}")))?
            {
                entries.push(Value::Host(AtmanPayload::Path(entry.path())));
            }
            entries.sort_by(|a, b| match (a, b) {
                (Value::Host(AtmanPayload::Path(a)), Value::Host(AtmanPayload::Path(b))) => {
                    a.cmp(b)
                }
                _ => std::cmp::Ordering::Equal,
            });
            Ok(Value::List(entries))
        })
    }
}

fn extract_path(args: &ToolArgs, name: &str, pos: usize) -> Result<PathBuf, RuntimeError> {
    let value = match args.named(name) {
        Some(v) => v,
        None => args.positional(pos)?,
    };
    match value {
        Value::Host(AtmanPayload::Path(p)) => Ok(p.clone()),
        Value::Str(s) => Ok(PathBuf::from(s)),
        other => Err(RuntimeError::TypeMismatch {
            expected: "path or string".into(),
            actual: other.kind_name().into(),
        }),
    }
}

fn path_scheduling_claim(
    args: &ToolArgs,
    ctx: &ToolCtx,
    mode: AccessMode,
) -> Result<SchedulingClaims, RuntimeError> {
    let path = ctx.resolve_path(&extract_path(args, "path", 0)?)?;
    Ok(SchedulingClaims::declared([ResourceAccess::new(
        ResourceKey::Path(path),
        mode,
    )]))
}

fn workspace_approval_level(
    args: &ToolArgs,
    ctx: &ToolCtx,
    fallback: crate::tool::ApprovalLevel,
) -> crate::tool::ApprovalLevel {
    let inside = extract_path(args, "path", 0)
        .and_then(|path| Ok(ctx.resolve_path(&path)?.starts_with(ctx.resolve_cwd(None)?)));
    if matches!(inside, Ok(true)) {
        crate::tool::ApprovalLevel::Auto
    } else {
        fallback
    }
}

pub struct FsGrep;

impl Tool for FsGrep {
    fn name(&self) -> &str {
        "fs.grep"
    }

    fn tier(&self) -> Tier {
        Tier::One
    }

    fn approval_level(&self, args: &ToolArgs, ctx: &ToolCtx) -> ApprovalLevel {
        workspace_approval_level(args, ctx, ApprovalLevel::from_tier(self.tier()))
    }

    fn description(&self) -> Option<&str> {
        Some(
            "Search files under `path` for a regex `pattern` (like ripgrep). Returns matches \
             grouped by file with `context_lines` before + after each match. Honors .gitignore \
             and hidden-file rules by default. Params: pattern (regex, required), path (dir or \
             file, default cwd), context_lines (int 0..=10, default 3), case_sensitive (bool, \
             default false), limit (int, default 50 matches, max 200). Use this INSTEAD of \
             bash.exec + rg — it's faster and returns structured results.",
        )
    }

    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "pattern": {"type": "string"},
                "path": {"type": "string"},
                "context_lines": {"type": "integer", "default": 3},
                "case_sensitive": {"type": "boolean", "default": false},
                "limit": {"type": "integer", "default": 50}
            },
            "required": ["pattern"]
        })
    }

    fn scheduling_claims(
        &self,
        args: &ToolArgs,
        ctx: &ToolCtx,
    ) -> Result<SchedulingClaims, RuntimeError> {
        let root = ctx.resolve_cwd(grep_root(args)?.as_deref())?;
        Ok(SchedulingClaims::declared([ResourceAccess::read(
            ResourceKey::Path(root),
        )]))
    }

    fn invocation_provenance(
        &self,
        args: &ToolArgs,
        ctx: &ToolCtx,
    ) -> Result<crate::permission::ResourceProvenance, RuntimeError> {
        crate::permission::ResourceProvenance::for_ctx(ctx)
            .with_cwd(ctx, grep_root(args)?.as_deref())
    }

    fn call<'a>(&'a self, args: ToolArgs, ctx: &'a ToolCtx) -> BoxFut<'a, ToolResult> {
        Box::pin(async move { fs_grep_impl(args, ctx).await })
    }
}

fn grep_root(args: &ToolArgs) -> Result<Option<PathBuf>, RuntimeError> {
    match args.named("path") {
        Some(Value::Str(s)) => Ok(Some(PathBuf::from(s))),
        Some(Value::Host(AtmanPayload::Path(p))) => Ok(Some(p.clone())),
        Some(other) => Err(RuntimeError::TypeMismatch {
            expected: "path or string".into(),
            actual: other.kind_name().into(),
        }),
        None => Ok(None),
    }
}

async fn fs_grep_impl(args: ToolArgs, ctx: &ToolCtx) -> ToolResult {
    let pattern = extract_string(&args, "pattern", 0)?;
    if pattern.is_empty() {
        return Err(RuntimeError::ToolFailed("fs.grep: empty pattern".into()));
    }
    let explicit = grep_root(&args)?;
    let base_path = ctx.resolve_cwd(explicit.as_deref())?;
    let context_lines: usize = match args.named("context_lines") {
        Some(Value::Int(n)) if *n >= 0 => (*n as usize).min(10),
        _ => 3,
    };
    let case_sensitive = matches!(args.named("case_sensitive"), Some(Value::Bool(true)));
    let limit: usize = match args.named("limit") {
        Some(Value::Int(n)) if *n > 0 => (*n as usize).min(200),
        _ => 50,
    };
    let re = regex::RegexBuilder::new(&pattern)
        .case_insensitive(!case_sensitive)
        .build()
        .map_err(|e| RuntimeError::ToolFailed(format!("fs.grep: invalid regex: {e}")))?;
    let walker = ignore::WalkBuilder::new(&base_path).build();
    let mut hits: Vec<Value> = Vec::new();
    for entry in walker {
        if hits.len() >= limit {
            break;
        }
        let entry = match entry {
            Ok(e) => e,
            Err(_) => continue,
        };
        if entry.file_type().is_none_or(|ft| !ft.is_file()) {
            continue;
        }
        let contents = match tokio::fs::read_to_string(entry.path()).await {
            Ok(c) => c,
            Err(_) => continue,
        };
        let lines: Vec<&str> = contents.lines().collect();
        for (idx, line) in lines.iter().enumerate() {
            if !re.is_match(line) {
                continue;
            }
            let before_start = idx.saturating_sub(context_lines);
            let after_end = (idx + context_lines + 1).min(lines.len());
            let before: Vec<Value> = lines[before_start..idx]
                .iter()
                .map(|s| Value::Str((*s).to_string()))
                .collect();
            let after: Vec<Value> = lines[idx + 1..after_end]
                .iter()
                .map(|s| Value::Str((*s).to_string()))
                .collect();
            hits.push(Value::Struct(vec![
                (
                    "file".into(),
                    Value::Str(entry.path().display().to_string()),
                ),
                ("line".into(), Value::Int((idx + 1) as i64)),
                ("before".into(), Value::List(before)),
                ("match".into(), Value::Str((*line).to_string())),
                ("after".into(), Value::List(after)),
            ]));
            if hits.len() >= limit {
                break;
            }
        }
    }
    Ok(Value::List(hits))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn scheduling_claims_normalize_paths_and_preserve_directory_conflicts() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("nested.txt");
        let ctx = ToolCtx::new();
        let path_args = ToolArgs {
            named: vec![("path".into(), Value::Host(AtmanPayload::Path(path.clone())))],
            ..ToolArgs::default()
        };
        let grep_args = ToolArgs {
            named: vec![
                ("pattern".into(), Value::Str("needle".into())),
                (
                    "path".into(),
                    Value::Host(AtmanPayload::Path(dir.path().to_path_buf())),
                ),
            ],
            ..ToolArgs::default()
        };

        let read = FsRead.scheduling_claims(&path_args, &ctx).unwrap();
        let write = FsWrite.scheduling_claims(&path_args, &ctx).unwrap();
        let grep = FsGrep.scheduling_claims(&grep_args, &ctx).unwrap();

        assert_eq!(
            read.accesses,
            vec![ResourceAccess::read(ResourceKey::Path(
                ctx.resolve_path(&path).unwrap()
            ))]
        );
        assert!(!read.conflicts_with(&read));
        assert!(read.conflicts_with(&write));
        assert!(grep.conflicts_with(&write));
    }

    #[test]
    fn new_file_preview_marks_every_content_line_as_an_insertion() {
        let diff = unified_diff_preview("new.rs", "", "first\nsecond\n");
        assert!(diff.lines().any(|line| line == "+first"));
        assert!(diff.lines().any(|line| line == "+second"));
        assert!(!diff.lines().any(|line| line == "first" || line == "second"));
    }

    #[tokio::test]
    async fn fs_read_returns_file_content() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("hello.txt");
        tokio::fs::write(&path, b"hi from atman").await.unwrap();

        let ctx = ToolCtx::new();
        let args = ToolArgs {
            positional: vec![Value::Host(AtmanPayload::Path(path))],
            named: vec![],
        };
        let v = FsRead.call(args, &ctx).await.unwrap();
        assert!(matches!(v, Value::Str(s) if s == "hi from atman"));
    }

    fn field<'a>(fields: &'a [(String, Value)], name: &str) -> &'a Value {
        fields
            .iter()
            .find_map(|(field, value)| (field == name).then_some(value))
            .unwrap_or_else(|| panic!("missing {name}"))
    }

    fn oversized_read_parts(value: Value) -> (String, String, usize) {
        let Value::Struct(fields) = value else {
            panic!("expected bounded fs.read struct");
        };
        let names: Vec<&str> = fields.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "content",
                "truncated",
                "total_lines",
                "total_bytes",
                "output_id",
                "next",
            ]
        );
        assert!(matches!(field(&fields, "truncated"), Value::Bool(true)));
        assert!(matches!(field(&fields, "total_lines"), Value::Int(_)));
        assert!(matches!(field(&fields, "total_bytes"), Value::Int(_)));
        let content = match field(&fields, "content") {
            Value::Str(content) => content.clone(),
            _ => panic!("expected content string"),
        };
        let output_id = match field(&fields, "output_id") {
            Value::Str(output_id) => output_id.clone(),
            _ => panic!("expected output_id string"),
        };
        let Value::Struct(next) = field(&fields, "next") else {
            panic!("expected next struct");
        };
        let next_names: Vec<&str> = next.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(next_names, vec!["mode", "offset", "has_more"]);
        assert!(matches!(field(next, "mode"), Value::Str(mode) if mode == "bytes"));
        assert!(matches!(field(next, "has_more"), Value::Bool(true)));
        let offset = match field(next, "offset") {
            Value::Int(offset) => *offset as usize,
            _ => panic!("expected byte offset"),
        };
        (content, output_id, offset)
    }

    #[tokio::test]
    async fn fs_read_oversized_utf8_reassembles_with_output_read_bytes() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("long.txt");
        let original = "你好世界🚀".repeat(100);
        tokio::fs::write(&path, &original).await.unwrap();
        let budget = crate::tools::tool_output::ToolOutputBudget {
            max_lines: 4,
            max_bytes: 40,
            max_line_bytes: 20,
        };
        let mut ctx = ToolCtx::new().with_session_dir(dir.path().to_path_buf());
        ctx.tool_output_budget = budget;

        let result = FsRead
            .call(
                ToolArgs {
                    positional: vec![Value::Host(AtmanPayload::Path(path))],
                    named: vec![],
                },
                &ctx,
            )
            .await
            .unwrap();
        let (mut assembled, output_id, mut offset) = oversized_read_parts(result);
        assert_eq!(offset, assembled.len());
        loop {
            let page = crate::tools::tool_output::OutputRead
                .call(
                    ToolArgs {
                        positional: vec![],
                        named: vec![
                            ("output_id".into(), Value::Str(output_id.clone())),
                            ("byte_offset".into(), Value::Int(offset as i64)),
                            ("byte_limit".into(), Value::Int(40)),
                        ],
                    },
                    &ctx,
                )
                .await
                .unwrap();
            let Value::Struct(fields) = page else {
                panic!("expected output.read page");
            };
            assert!(matches!(field(&fields, "mode"), Value::Str(mode) if mode == "bytes"));
            assert!(
                matches!(field(&fields, "offset"), Value::Int(value) if *value == offset as i64)
            );
            let content = match field(&fields, "content") {
                Value::Str(content) => content,
                _ => panic!("expected output.read content"),
            };
            assembled.push_str(content);
            let has_more = matches!(field(&fields, "has_more"), Value::Bool(true));
            if !has_more {
                break;
            }
            let next_offset = match field(&fields, "next_offset") {
                Value::Int(value) => *value as usize,
                _ => panic!("expected output.read next_offset"),
            };
            assert!(next_offset > offset);
            offset = next_offset;
        }
        assert_eq!(assembled, original);
    }

    #[tokio::test]
    async fn fs_read_oversized_file_reassembles_with_output_read_lines() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("lines.txt");
        let original = "first\nsecond\nthird\n";
        tokio::fs::write(&path, original).await.unwrap();
        let budget = crate::tools::tool_output::ToolOutputBudget {
            max_lines: 1,
            max_bytes: 64,
            max_line_bytes: 64,
        };
        let mut ctx = ToolCtx::new().with_session_dir(dir.path().to_path_buf());
        ctx.tool_output_budget = budget;

        let result = FsRead
            .call(
                ToolArgs {
                    positional: vec![Value::Host(AtmanPayload::Path(path))],
                    named: vec![],
                },
                &ctx,
            )
            .await
            .unwrap();
        let (_, output_id, _) = oversized_read_parts(result);
        let store = ctx.output_store.as_deref().unwrap();
        let mut assembled = String::new();
        let mut offset = 0;
        loop {
            let page = store.read_lines(&output_id, offset, 1, budget).unwrap();
            assembled.push_str(&page.content);
            if !page.has_more {
                break;
            }
            offset = page.next_offset;
        }
        assert_eq!(assembled, original);
    }

    #[tokio::test]
    async fn fs_read_oversized_explicit_slice_registers_full_file() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("limited.txt");
        let original = "one\ntwo\nthree\n";
        tokio::fs::write(&path, original).await.unwrap();
        let budget = crate::tools::tool_output::ToolOutputBudget {
            max_lines: 2,
            max_bytes: 12,
            max_line_bytes: 12,
        };
        let mut ctx = ToolCtx::new().with_session_dir(dir.path().to_path_buf());
        ctx.tool_output_budget = budget;
        let result = FsRead
            .call(
                ToolArgs {
                    positional: vec![Value::Host(AtmanPayload::Path(path))],
                    named: vec![
                        ("offset".into(), Value::Int(2)),
                        ("limit".into(), Value::Int(100)),
                    ],
                },
                &ctx,
            )
            .await
            .unwrap();
        let (head, output_id, offset) = oversized_read_parts(result);
        assert!(!head.is_empty());
        assert!(offset <= original.len());
        let mut assembled = String::new();
        let mut page_offset = 0;
        loop {
            let page = ctx
                .output_store
                .as_deref()
                .unwrap()
                .read_bytes(&output_id, page_offset, original.len(), budget)
                .unwrap();
            assert_eq!(page.offset, page_offset);
            assembled.push_str(&page.content);
            if !page.has_more {
                break;
            }
            assert!(page.next_offset > page_offset);
            page_offset = page.next_offset;
        }
        assert_eq!(assembled, original);
    }

    #[tokio::test]
    async fn fs_read_oversized_without_output_store_returns_clear_error() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("long.txt");
        tokio::fs::write(&path, "x".repeat(100)).await.unwrap();
        let mut ctx = ToolCtx::new();
        ctx.tool_output_budget = crate::tools::tool_output::ToolOutputBudget {
            max_lines: 1,
            max_bytes: 10,
            max_line_bytes: 10,
        };

        let error = FsRead
            .call(
                ToolArgs {
                    positional: vec![Value::Host(AtmanPayload::Path(path))],
                    named: vec![],
                },
                &ctx,
            )
            .await
            .unwrap_err();
        assert!(
            matches!(error, RuntimeError::ToolFailed(message) if message.contains("no output_id is available for output.read"))
        );
    }

    #[tokio::test]
    async fn fs_read_offset_past_end_keeps_diagnostic_under_tiny_budget() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("short.txt");
        tokio::fs::write(&path, "one\n").await.unwrap();
        let mut ctx = ToolCtx::new().with_session_dir(dir.path().to_path_buf());
        ctx.tool_output_budget = crate::tools::tool_output::ToolOutputBudget {
            max_lines: 1,
            max_bytes: 1,
            max_line_bytes: 1,
        };

        let result = FsRead
            .call(
                ToolArgs {
                    positional: vec![Value::Host(AtmanPayload::Path(path))],
                    named: vec![("offset".into(), Value::Int(20))],
                },
                &ctx,
            )
            .await
            .unwrap();
        assert!(matches!(
            result,
            Value::Str(message) if message.contains("offset=20 exceeds file length 1")
        ));
    }

    #[tokio::test]
    async fn fs_read_accepts_string_path() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("x.txt");
        tokio::fs::write(&path, b"ok").await.unwrap();

        let ctx = ToolCtx::new();
        let args = ToolArgs {
            positional: vec![Value::Str(path.to_string_lossy().into())],
            named: vec![],
        };
        let v = FsRead.call(args, &ctx).await.unwrap();
        assert!(matches!(v, Value::Str(s) if s == "ok"));
    }

    #[tokio::test]
    async fn fs_read_missing_file_returns_tool_failed() {
        let dir = TempDir::new().unwrap();
        let ctx = ToolCtx::new();
        let args = ToolArgs {
            positional: vec![Value::Host(AtmanPayload::Path(dir.path().join("nope")))],
            named: vec![],
        };
        let err = FsRead.call(args, &ctx).await.unwrap_err();
        assert!(matches!(err, RuntimeError::ToolFailed(_)));
    }

    #[tokio::test]
    async fn fs_list_returns_sorted_paths() {
        let dir = TempDir::new().unwrap();
        tokio::fs::write(dir.path().join("b.txt"), b"")
            .await
            .unwrap();
        tokio::fs::write(dir.path().join("a.txt"), b"")
            .await
            .unwrap();

        let ctx = ToolCtx::new();
        let args = ToolArgs {
            positional: vec![Value::Host(AtmanPayload::Path(dir.path().to_path_buf()))],
            named: vec![],
        };
        let v = FsList.call(args, &ctx).await.unwrap();
        if let Value::List(items) = v {
            assert_eq!(items.len(), 2);
            if let Value::Host(AtmanPayload::Path(p)) = &items[0] {
                assert!(p.ends_with("a.txt"));
            } else {
                panic!("expected path");
            }
        } else {
            panic!("expected list");
        }
    }

    #[tokio::test]
    async fn missing_positional_is_missing_arg_error() {
        let ctx = ToolCtx::new();
        let args = ToolArgs::default();
        let err = FsRead.call(args, &ctx).await.unwrap_err();
        assert!(matches!(err, RuntimeError::MissingArg(_)));
    }

    #[tokio::test]
    async fn fs_read_offset_limit_returns_slice_with_header() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("multi.txt");
        tokio::fs::write(&path, b"line1\nline2\nline3\nline4\nline5\n")
            .await
            .unwrap();
        let ctx = ToolCtx::new();
        let args = ToolArgs {
            positional: vec![Value::Host(AtmanPayload::Path(path.clone()))],
            named: vec![
                ("offset".into(), Value::Int(2)),
                ("limit".into(), Value::Int(2)),
            ],
        };
        let v = FsRead.call(args, &ctx).await.unwrap();
        let s = match v {
            Value::Str(s) => s,
            _ => panic!(),
        };
        assert!(s.contains("lines 2-3 of 5"), "header missing: {s}");
        assert!(s.contains("line2\nline3"), "body wrong: {s}");
        assert!(!s.contains("line1"));
        assert!(!s.contains("line4"));
    }

    #[tokio::test]
    async fn fs_read_offset_past_end_reports_bounds() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("short.txt");
        tokio::fs::write(&path, b"only\n").await.unwrap();
        let ctx = ToolCtx::new();
        let args = ToolArgs {
            positional: vec![Value::Host(AtmanPayload::Path(path))],
            named: vec![("offset".into(), Value::Int(99))],
        };
        let v = FsRead.call(args, &ctx).await.unwrap();
        let s = match v {
            Value::Str(s) => s,
            _ => panic!(),
        };
        assert!(s.contains("offset=99 exceeds"), "expected bounds msg: {s}");
    }

    #[tokio::test]
    async fn fs_edit_unique_match_replaces_and_returns_diff_summary() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("code.rs");
        tokio::fs::write(&path, b"fn foo() {}\nfn bar() {}\n")
            .await
            .unwrap();
        let ctx = ToolCtx::new();
        let args = ToolArgs {
            positional: vec![],
            named: vec![
                ("path".into(), Value::Host(AtmanPayload::Path(path.clone()))),
                ("old_string".into(), Value::Str("fn foo() {}".into())),
                (
                    "new_string".into(),
                    Value::Str("fn foo() { println!(\"hi\"); }".into()),
                ),
            ],
        };
        let v = FsEdit.call(args, &ctx).await.unwrap();
        let s = match v {
            Value::Struct(fields) => fields
                .into_iter()
                .find(|(k, _)| k == "summary")
                .map(|(_, v)| match v {
                    Value::Str(s) => s,
                    _ => panic!(),
                })
                .unwrap(),
            _ => panic!(),
        };
        assert!(s.contains("replaced 1 occurrence"), "summary: {s}");
        assert!(s.contains("line 1"));
        let updated = tokio::fs::read_to_string(&path).await.unwrap();
        assert!(updated.starts_with("fn foo() { println!(\"hi\"); }\n"));
        assert!(updated.contains("fn bar() {}"));
    }

    #[tokio::test]
    async fn fs_edit_preview_resolves_relative_path_in_managed_workspace() {
        let dir = TempDir::new().unwrap();
        assert!(std::env::current_dir().unwrap().join("Cargo.toml").exists());
        tokio::fs::write(dir.path().join("Cargo.toml"), b"managed-before\n")
            .await
            .unwrap();
        let ctx = ToolCtx::new().with_workspace(crate::git_workspace::WorkspaceBinding {
            workspace_id: "test".into(),
            repository_root: dir.path().to_path_buf(),
            path: dir.path().to_path_buf(),
            branch: None,
        });
        let args = ToolArgs {
            positional: vec![],
            named: vec![
                (
                    "path".into(),
                    Value::Host(AtmanPayload::Path(PathBuf::from("Cargo.toml"))),
                ),
                ("old_string".into(), Value::Str("managed-before".into())),
                ("new_string".into(), Value::Str("managed-after".into())),
            ],
        };

        let preview = FsEdit.preview_call(&args, &ctx).await.unwrap();

        assert!(preview.contains("-managed-before"));
        assert!(preview.contains("+managed-after"));
        assert!(preview.contains(&dir.path().join("Cargo.toml").display().to_string()));
        assert!(!preview.contains("[workspace]"));
    }

    #[tokio::test]
    async fn fs_edit_missing_match_returns_similar_lines_hint() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("code.rs");
        tokio::fs::write(&path, b"fn foo() {}\nfn baz() {}\n")
            .await
            .unwrap();
        let ctx = ToolCtx::new();
        let args = ToolArgs {
            positional: vec![],
            named: vec![
                ("path".into(), Value::Host(AtmanPayload::Path(path))),
                ("old_string".into(), Value::Str("fn bar() {}".into())),
                ("new_string".into(), Value::Str("changed".into())),
            ],
        };
        let err = FsEdit.call(args, &ctx).await.unwrap_err();
        let msg = format!("{err}");
        assert!(msg.contains("not found"), "msg: {msg}");
        assert!(
            msg.contains("line 1") || msg.contains("line 2"),
            "msg: {msg}"
        );
    }

    #[tokio::test]
    async fn fs_edit_ambiguous_match_reports_locations() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("code.rs");
        tokio::fs::write(&path, b"TODO\nline\nTODO\n")
            .await
            .unwrap();
        let ctx = ToolCtx::new();
        let args = ToolArgs {
            positional: vec![],
            named: vec![
                ("path".into(), Value::Host(AtmanPayload::Path(path))),
                ("old_string".into(), Value::Str("TODO".into())),
                ("new_string".into(), Value::Str("DONE".into())),
            ],
        };
        let err = FsEdit.call(args, &ctx).await.unwrap_err();
        let msg = format!("{err}");
        assert!(msg.contains("matches 2 times"), "msg: {msg}");
        assert!(msg.contains("line 1"));
        assert!(msg.contains("line 3"));
        assert!(msg.contains("replace_all=true"));
    }

    #[tokio::test]
    async fn fs_edit_replace_all_replaces_every_occurrence() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("code.rs");
        tokio::fs::write(&path, b"TODO\nTODO\nTODO\n")
            .await
            .unwrap();
        let ctx = ToolCtx::new();
        let args = ToolArgs {
            positional: vec![],
            named: vec![
                ("path".into(), Value::Host(AtmanPayload::Path(path.clone()))),
                ("old_string".into(), Value::Str("TODO".into())),
                ("new_string".into(), Value::Str("DONE".into())),
                ("replace_all".into(), Value::Bool(true)),
            ],
        };
        FsEdit.call(args, &ctx).await.unwrap();
        let after = tokio::fs::read_to_string(&path).await.unwrap();
        assert_eq!(after, "DONE\nDONE\nDONE\n");
    }

    #[tokio::test]
    async fn fs_edit_noop_rejected() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("code.rs");
        tokio::fs::write(&path, b"same\n").await.unwrap();
        let ctx = ToolCtx::new();
        let args = ToolArgs {
            positional: vec![],
            named: vec![
                ("path".into(), Value::Host(AtmanPayload::Path(path))),
                ("old_string".into(), Value::Str("same".into())),
                ("new_string".into(), Value::Str("same".into())),
            ],
        };
        let err = FsEdit.call(args, &ctx).await.unwrap_err();
        assert!(format!("{err}").contains("no-op"));
    }

    #[tokio::test]
    async fn fs_edit_requires_prior_read_when_tracker_present() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("code.rs");
        tokio::fs::write(&path, b"foo\n").await.unwrap();
        let ctx = ToolCtx::new().with_read_files(std::sync::Arc::new(std::sync::Mutex::new(
            std::collections::HashSet::new(),
        )));
        let args = ToolArgs {
            positional: vec![],
            named: vec![
                ("path".into(), Value::Host(AtmanPayload::Path(path))),
                ("old_string".into(), Value::Str("foo".into())),
                ("new_string".into(), Value::Str("bar".into())),
            ],
        };
        let err = FsEdit.call(args, &ctx).await.unwrap_err();
        assert!(format!("{err}").contains("has not been read"));
    }

    #[tokio::test]
    async fn fs_edit_allowed_after_fs_read() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("code.rs");
        tokio::fs::write(&path, b"foo\n").await.unwrap();
        let tracker = std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashSet::new()));
        let ctx = ToolCtx::new().with_read_files(tracker);
        let read_args = ToolArgs {
            positional: vec![Value::Host(AtmanPayload::Path(path.clone()))],
            named: vec![],
        };
        FsRead.call(read_args, &ctx).await.unwrap();
        let edit_args = ToolArgs {
            positional: vec![],
            named: vec![
                ("path".into(), Value::Host(AtmanPayload::Path(path.clone()))),
                ("old_string".into(), Value::Str("foo".into())),
                ("new_string".into(), Value::Str("bar".into())),
            ],
        };
        FsEdit.call(edit_args, &ctx).await.unwrap();
    }

    #[tokio::test]
    async fn fs_edit_new_string_containing_old_string_does_not_loop() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("code.rs");
        tokio::fs::write(&path, b"foo bar\n").await.unwrap();
        let ctx = ToolCtx::new();
        let args = ToolArgs {
            positional: vec![],
            named: vec![
                ("path".into(), Value::Host(AtmanPayload::Path(path.clone()))),
                ("old_string".into(), Value::Str("foo".into())),
                ("new_string".into(), Value::Str("foo foo".into())),
            ],
        };
        FsEdit.call(args, &ctx).await.unwrap();
        let after = tokio::fs::read_to_string(&path).await.unwrap();
        assert_eq!(after, "foo foo bar\n");
    }

    #[tokio::test]
    async fn fs_read_resolves_relative_path_in_managed_workspace() {
        let dir = TempDir::new().unwrap();
        tokio::fs::write(dir.path().join("relative.txt"), b"workspace\n")
            .await
            .unwrap();
        let ctx = ToolCtx::new().with_workspace(crate::git_workspace::WorkspaceBinding {
            workspace_id: "test".into(),
            repository_root: dir.path().to_path_buf(),
            path: dir.path().to_path_buf(),
            branch: None,
        });
        let args = ToolArgs {
            positional: vec![Value::Host(AtmanPayload::Path(PathBuf::from(
                "relative.txt",
            )))],
            named: vec![],
        };

        let value = FsRead.call(args, &ctx).await.unwrap();
        assert!(matches!(value, Value::Str(text) if text == "workspace\n"));
    }

    #[tokio::test]
    async fn fs_read_without_offset_limit_is_backward_compatible() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("plain.txt");
        tokio::fs::write(&path, b"one\ntwo\n").await.unwrap();
        let ctx = ToolCtx::new();
        let args = ToolArgs {
            positional: vec![Value::Host(AtmanPayload::Path(path))],
            named: vec![],
        };
        let v = FsRead.call(args, &ctx).await.unwrap();
        assert!(matches!(v, Value::Str(s) if s == "one\ntwo\n"));
    }

    #[tokio::test]
    async fn fs_read_anchor_jumps_to_matched_line_with_context() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("story.txt");
        let body = (1..=20)
            .map(|i| format!("line {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        tokio::fs::write(&path, body.as_bytes()).await.unwrap();
        let ctx = ToolCtx::new();
        let args = ToolArgs {
            positional: vec![Value::Host(AtmanPayload::Path(path))],
            named: vec![
                ("anchor".into(), Value::Str("line 10".into())),
                ("context".into(), Value::Int(2)),
            ],
        };
        let v = FsRead.call(args, &ctx).await.unwrap();
        let text = match v {
            Value::Str(s) => s,
            other => panic!("expected string, got {other:?}"),
        };
        assert!(text.contains("lines 8-12"), "header was: {text}");
        assert!(text.contains("line 10"));
        assert!(!text.contains("line 7"), "context boundary respected");
    }

    #[tokio::test]
    async fn fs_read_anchor_missing_reports_error() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("body.txt");
        tokio::fs::write(&path, b"only this line\n").await.unwrap();
        let ctx = ToolCtx::new();
        let args = ToolArgs {
            positional: vec![Value::Host(AtmanPayload::Path(path))],
            named: vec![("anchor".into(), Value::Str("nope".into()))],
        };
        let err = FsRead.call(args, &ctx).await.unwrap_err();
        assert!(format!("{err}").contains("anchor `nope` not found"));
    }

    #[tokio::test]
    async fn fs_grep_finds_matches_with_context() {
        let dir = TempDir::new().unwrap();
        let file_a = dir.path().join("a.txt");
        tokio::fs::write(&file_a, b"foo\nhello world\nbar\nbaz\n")
            .await
            .unwrap();
        let ctx = ToolCtx::new();
        let args = ToolArgs {
            positional: Vec::new(),
            named: vec![
                ("pattern".into(), Value::Str("world".into())),
                (
                    "path".into(),
                    Value::Str(dir.path().to_string_lossy().to_string()),
                ),
                ("context_lines".into(), Value::Int(1)),
            ],
        };
        let out = FsGrep.call(args, &ctx).await.unwrap();
        let items = match out {
            Value::List(v) => v,
            other => panic!("expected list, got {other:?}"),
        };
        assert_eq!(items.len(), 1);
        let fields = match &items[0] {
            Value::Struct(f) => f.clone(),
            other => panic!("expected struct, got {other:?}"),
        };
        let matched = fields.iter().find(|(k, _)| k == "match").unwrap();
        assert!(matches!(&matched.1, Value::Str(s) if s == "hello world"));
        let line = fields.iter().find(|(k, _)| k == "line").unwrap();
        assert!(matches!(line.1, Value::Int(2)));
    }

    #[tokio::test]
    async fn fs_grep_case_insensitive_by_default() {
        let dir = TempDir::new().unwrap();
        tokio::fs::write(dir.path().join("b.txt"), b"HELLO World")
            .await
            .unwrap();
        let ctx = ToolCtx::new();
        let args = ToolArgs {
            positional: Vec::new(),
            named: vec![
                ("pattern".into(), Value::Str("hello".into())),
                (
                    "path".into(),
                    Value::Str(dir.path().to_string_lossy().to_string()),
                ),
            ],
        };
        let out = FsGrep.call(args, &ctx).await.unwrap();
        let n = match out {
            Value::List(v) => v.len(),
            _ => 0,
        };
        assert_eq!(n, 1);
    }

    #[tokio::test]
    async fn fs_read_allows_explicit_external_path_in_managed_context() {
        let workspace = TempDir::new().unwrap();
        let ctx = ToolCtx::new()
            .with_fs_access(crate::fs_access::FsAccessPolicy::workspace_write(
                workspace.path().into(),
            ))
            .with_workspace(crate::git_workspace::WorkspaceBinding {
                workspace_id: "test".into(),
                repository_root: workspace.path().into(),
                path: workspace.path().into(),
                branch: None,
            });
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        let value = FsRead
            .call(
                ToolArgs {
                    positional: vec![Value::Host(AtmanPayload::Path(path))],
                    named: vec![],
                },
                &ctx,
            )
            .await
            .unwrap();
        assert!(matches!(value, Value::Str(text) if text.contains("[package]")));
    }

    #[tokio::test]
    async fn fs_write_external_temp_path_is_allowed_in_managed_context() {
        let workspace = TempDir::new().unwrap();
        let external = TempDir::new().unwrap();
        let target = external.path().join("allowed.txt");
        let ctx = ToolCtx::new()
            .with_fs_access(crate::fs_access::FsAccessPolicy::workspace_write(
                workspace.path().into(),
            ))
            .with_workspace(crate::git_workspace::WorkspaceBinding {
                workspace_id: "test".into(),
                repository_root: workspace.path().into(),
                path: workspace.path().into(),
                branch: None,
            });
        FsWrite
            .call(
                ToolArgs {
                    positional: vec![],
                    named: vec![
                        (
                            "path".into(),
                            Value::Host(AtmanPayload::Path(target.clone())),
                        ),
                        ("content".into(), Value::Str("ok".into())),
                    ],
                },
                &ctx,
            )
            .await
            .unwrap();
        assert_eq!(std::fs::read_to_string(target).unwrap(), "ok");
    }

    #[tokio::test]
    async fn fs_write_blocked_outside_workspace() {
        let workspace = TempDir::new().unwrap();
        let policy = crate::fs_access::FsAccessPolicy::workspace_write(workspace.path().into());
        let ctx = ToolCtx::new().with_fs_access(policy);
        // /etc sits outside every workspace and the tempdir whitelist on
        // all supported platforms. The boundary check must reject before
        // tokio::fs::write is ever invoked, so the file is never touched
        // even if the test happened to run as root.
        let args = ToolArgs {
            positional: vec![],
            named: vec![
                (
                    "path".into(),
                    Value::Host(AtmanPayload::Path(PathBuf::from("/etc/atman-evil"))),
                ),
                ("content".into(), Value::Str("pwned".into())),
            ],
        };
        let err = FsWrite.call(args, &ctx).await.unwrap_err();
        let msg = format!("{err}");
        assert!(msg.contains("outside workspace"), "got: {msg}");
        assert!(!std::path::Path::new("/etc/atman-evil").exists());
    }

    #[tokio::test]
    async fn fs_write_permitted_inside_workspace() {
        let workspace = TempDir::new().unwrap();
        let policy = crate::fs_access::FsAccessPolicy::workspace_write(workspace.path().into());
        let ctx = ToolCtx::new().with_fs_access(policy);
        let target = workspace.path().join("nested/deeper/note.txt");
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        let args = ToolArgs {
            positional: vec![],
            named: vec![
                (
                    "path".into(),
                    Value::Host(AtmanPayload::Path(target.clone())),
                ),
                ("content".into(), Value::Str("ok".into())),
            ],
        };
        FsWrite.call(args, &ctx).await.unwrap();
        assert_eq!(tokio::fs::read_to_string(&target).await.unwrap(), "ok");
    }

    #[tokio::test]
    async fn fs_write_permitted_under_danger_full_access() {
        let outside = TempDir::new().unwrap();
        let ctx =
            ToolCtx::new().with_fs_access(crate::fs_access::FsAccessPolicy::danger_full_access());
        let target = outside.path().join("wide.txt");
        let args = ToolArgs {
            positional: vec![],
            named: vec![
                (
                    "path".into(),
                    Value::Host(AtmanPayload::Path(target.clone())),
                ),
                ("content".into(), Value::Str("go".into())),
            ],
        };
        FsWrite.call(args, &ctx).await.unwrap();
        assert!(target.exists());
    }

    #[tokio::test]
    async fn fs_grep_respects_gitignore() {
        let dir = TempDir::new().unwrap();
        tokio::fs::write(dir.path().join(".ignore"), b"skip.txt\n")
            .await
            .unwrap();
        tokio::fs::write(dir.path().join("skip.txt"), b"needle")
            .await
            .unwrap();
        tokio::fs::write(dir.path().join("keep.txt"), b"needle")
            .await
            .unwrap();
        let ctx = ToolCtx::new();
        let args = ToolArgs {
            positional: Vec::new(),
            named: vec![
                ("pattern".into(), Value::Str("needle".into())),
                (
                    "path".into(),
                    Value::Str(dir.path().to_string_lossy().to_string()),
                ),
            ],
        };
        let out = FsGrep.call(args, &ctx).await.unwrap();
        let items = match out {
            Value::List(v) => v,
            _ => panic!("list"),
        };
        assert_eq!(items.len(), 1, "gitignored file should be skipped");
    }
}
