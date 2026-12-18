//! The one rule that says whether a tool that returned Ok reports that its own work failed.

/// True when a tool that itself returned Ok reports that its work failed.
/// The local status writers (live result, history restore, native restore) and the
/// activity counters and the daemon's conversation pages use this next to the result's
/// `is_error`.
/// MCP results are matched by shape, but only for `mcp.` tools: `mcp.status` and friends
/// return lists or bools, and a file read must not turn into a failure because its text
/// looks like an MCP result.
pub fn tool_result_failed(tool: &str, content: &str) -> bool {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(content) else {
        return false;
    };
    let flag = |key: &str| value.get(key).and_then(|v| v.as_bool());
    let int = |key: &str| value.get(key).and_then(|v| v.as_i64());
    let has = |key: &str| value.get(key).is_some();
    match tool {
        // Wrapped MCP result (`is_error` + `raw`) or raw MCP result (`isError` + content,
        // e.g. structuredContent only).
        _ if tool.starts_with("mcp.") => {
            (flag("is_error") == Some(true) && has("raw"))
                || (flag("isError") == Some(true) && (has("content") || has("structuredContent")))
        }
        // Only an exited process has `exit_code`; a timeout or launch failure has a
        // `status` instead. A user kill (`killed`) is not a failure.
        "bash.spawn" | "bash.status" => {
            matches!(
                value.get("status").and_then(|v| v.as_str()),
                Some("timed_out" | "failed")
            ) || int("exit_code").is_some_and(|c| c != 0)
        }
        // A chunk read of a process that failed or timed out: its card's status word is red.
        "bash.output" => matches!(
            value.get("status").and_then(|v| v.as_str()),
            Some("timed_out" | "failed")
        ),
        "test.run" => int("exit").is_some_and(|c| c != 0) || flag("timed_out") == Some(true),
        "workspace.offload" => {
            flag("timed_out") == Some(true) || int("exit_code").is_some_and(|c| c != 0)
        }
        "git.push" => flag("ok") == Some(false),
        "flow.check" => flag("valid") == Some(false),
        // The child's turn failed. The call itself worked, but its card is red, so the row agrees.
        "flow.result" => {
            value
                .pointer("/completion/result/kind")
                .and_then(|v| v.as_str())
                == Some("failed")
        }
        // The tool returns an HTTP error status as data, not as a tool error.
        "web.fetch" => int("status").is_some_and(|status| status >= 400),
        // `hunk.apply` with skipped hunks is not a failure: the caller chose them.
        // `form.ask` cancelled is not either: the user declined.
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_result_failed_reads_the_result_shape() {
        for (tool, content, failed) in [
            // MCP: wrapped, raw with structuredContent only, and an ok result.
            (
                "mcp.srv.t",
                r#"{"text":"x","is_error":true,"raw":{"content":[]}}"#,
                true,
            ),
            (
                "mcp.srv.t",
                r#"{"structuredContent":{"a":1},"isError":true}"#,
                true,
            ),
            (
                "mcp.srv.t",
                r#"{"text":"x","is_error":false,"raw":{}}"#,
                false,
            ),
            ("mcp.status", r#"[{"name":"srv","is_error":true}]"#, false),
            // The prefix is `mcp.` with the dot: a tool that only starts with the letters is not MCP.
            (
                "mcp",
                r#"{"text":"x","is_error":true,"raw":{"content":[]}}"#,
                false,
            ),
            (
                "mcpx.t",
                r#"{"structuredContent":{"a":1},"isError":true}"#,
                false,
            ),
            ("mcp.await", "true", false),
            // MCP-shaped text read from a file is not a failed read.
            (
                "fs.read",
                r#"{"text":"x","is_error":true,"raw":{"content":[]}}"#,
                false,
            ),
            (
                "bash.output",
                r#"{"isError":true,"content":[],"status":"exited"}"#,
                false,
            ),
            // A chunk read: only a failed or timed-out process turns the row red.
            ("bash.output", r#"{"chunk":"x","status":"failed"}"#, true),
            ("bash.output", r#"{"chunk":"","status":"timed_out"}"#, true),
            ("bash.output", r#"{"chunk":"x","status":"running"}"#, false),
            ("bash.output", r#"{"chunk":"x","status":"exited"}"#, false),
            ("bash.output", r#"{"chunk":"x","status":"killed"}"#, false),
            // Bash, with the shapes bash_bg.rs produces.
            (
                "bash.spawn",
                r#"{"handle":"b1","status":"exited","exit_code":2,"error":null,"output":""}"#,
                true,
            ),
            (
                "bash.spawn",
                r#"{"handle":"b1","status":"timed_out","exit_code":null,"error":null,"output":""}"#,
                true,
            ),
            (
                "bash.spawn",
                r#"{"handle":"b1","status":"failed","exit_code":null,"error":"spawn failed","output":""}"#,
                true,
            ),
            (
                "bash.status",
                r#"{"handle":"b1","status":"failed","error":"boom","bytes_total":0}"#,
                true,
            ),
            (
                "bash.status",
                r#"{"handle":"b1","status":"exited","exit_code":1}"#,
                true,
            ),
            (
                "bash.status",
                r#"{"handle":"b1","status":"timed_out","bytes_total":0}"#,
                true,
            ),
            // A user kill, a running process and a clean exit are not failures.
            ("bash.status", r#"{"handle":"b1","status":"killed"}"#, false),
            (
                "bash.spawn",
                r#"{"handle":"b1","status":"killed","exit_code":null,"output":""}"#,
                false,
            ),
            ("bash.spawn", r#"{"handle":"b1","status":"running"}"#, false),
            (
                "bash.status",
                r#"{"handle":"b1","status":"exited","exit_code":0}"#,
                false,
            ),
            // test.run
            ("test.run", r#"{"exit":101,"timed_out":false}"#, true),
            ("test.run", r#"{"exit":-1,"timed_out":true}"#, true),
            ("test.run", r#"{"exit":0,"timed_out":false}"#, false),
            // workspace.offload
            (
                "workspace.offload",
                r#"{"exit_code":1,"timed_out":false}"#,
                true,
            ),
            (
                "workspace.offload",
                r#"{"exit_code":null,"timed_out":true}"#,
                true,
            ),
            (
                "workspace.offload",
                r#"{"exit_code":0,"timed_out":false}"#,
                false,
            ),
            (
                "workspace.offload",
                r#"{"exit_code":null,"timed_out":false}"#,
                false,
            ),
            // git.push
            ("git.push", r#"{"ok":false,"stderr":"rejected"}"#, true),
            ("git.push", r#"{"ok":true}"#, false),
            ("git.status", r#"{"ok":false}"#, false),
            ("test.run", "not json", false),
            // flow.check reports invalid flows as data.
            (
                "flow.check",
                r#"{"valid":false,"errors":[],"warnings":[]}"#,
                true,
            ),
            (
                "flow.check",
                r#"{"valid":true,"errors":[],"warnings":[{}]}"#,
                false,
            ),
            ("flow.lint", r#"{"valid":false}"#, false),
            // A child whose turn failed: the result is data, the row agrees with the red card.
            (
                "flow.result",
                r#"{"completion":{"outcome":"failed","result":{"kind":"failed","value":{"ToolFailed":"x"}}}}"#,
                true,
            ),
            (
                "flow.result",
                r#"{"completion":{"outcome":"completed","result":{"kind":"returned","value":{"type":"string","value":"ok"}}}}"#,
                false,
            ),
            ("flow.result", r#"{"completion":null}"#, false),
            (
                "flow.output",
                r#"{"completion":{"result":{"kind":"failed"}}}"#,
                false,
            ),
            // web.fetch reports the HTTP status as data; 3xx and 2xx are not failures.
            ("web.fetch", r#"{"status":404,"body":"nope"}"#, true),
            ("web.fetch", r#"{"status":503,"body":""}"#, true),
            ("web.fetch", r#"{"status":400,"body":""}"#, true),
            ("web.fetch", r#"{"status":399,"body":""}"#, false),
            ("web.fetch", r#"{"status":200,"body":"ok"}"#, false),
            ("web.search", r#"{"status":404}"#, false),
            // Skipped hunks and a cancelled form are warnings or answers, not failures.
            (
                "hunk.apply",
                r#"{"status":"applied","applied_hunks":[1],"skipped_hunks":[2],"total_hunks":2}"#,
                false,
            ),
            ("form.ask", r#"{"kind":"cancelled"}"#, false),
        ] {
            assert_eq!(
                tool_result_failed(tool, content),
                failed,
                "{tool} {content}"
            );
        }
    }
}
