//! One-line warning text for diagnostic events that otherwise draw nothing.
//!
//! Every value comes from a provider, a watcher rule or a file name, so text is cleaned of control
//! characters and squeezed onto one line. Built when the record is synced, never while drawing.

use atman_runtime::event::Event;

use crate::history::summary::clean_text;

/// Provider and watcher text is cut at this many characters so a row stays a short note.
const FIELD_LIMIT: usize = 160;

fn field(value: &str) -> String {
    let text = clean_text(value)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if text.chars().count() > FIELD_LIMIT {
        format!(
            "{}…",
            text.chars().take(FIELD_LIMIT - 1).collect::<String>()
        )
    } else {
        text
    }
}

/// `61400` -> `61.4k`, `8000` -> `8k`, `412` -> `412`.
fn count(value: u64) -> String {
    if value < 1000 {
        return value.to_string();
    }
    let text = format!("{:.1}", value as f64 / 1000.0);
    match text.strip_suffix(".0").unwrap_or(&text) {
        "1000" => "1M".into(),
        text => format!("{text}k"),
    }
}

fn row(parts: impl IntoIterator<Item = String>) -> String {
    parts
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" · ")
}

/// The warning row text for the five diagnostic events, `None` for every other event.
pub(super) fn execution_warning(event: &Event) -> Option<String> {
    Some(match event {
        Event::ContentFilterHit {
            provider,
            model,
            category,
            action,
            ..
        } => {
            let source = [field(provider), field(model)]
                .into_iter()
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join(", ");
            row([
                "content filter".into(),
                field(category),
                if source.is_empty() {
                    field(action)
                } else {
                    format!("{} ({source})", field(action))
                },
            ])
        }
        Event::ContextTruncated {
            original_chars,
            result_chars,
            budget_tokens,
            ..
        } => row([
            "context cut".into(),
            format!(
                "{} → {} chars ({} tok budget)",
                count(*original_chars),
                count(*result_chars),
                count(*budget_tokens)
            ),
        ]),
        Event::WatchWarn {
            target,
            trigger,
            message,
            ..
        } => row([
            "watch".into(),
            field(target),
            match field(trigger) {
                trigger if trigger.is_empty() => trigger,
                trigger => format!("\"{trigger}\""),
            },
            field(message),
        ]),
        Event::AttachmentDegraded {
            file_basename,
            reason,
            ..
        } => row(["image degraded".into(), field(file_basename), field(reason)]),
        Event::LlmPartialCall {
            model,
            restart_reason,
            tokens_before_abort,
            ..
        } => row([
            "partial call".into(),
            field(model),
            field(restart_reason),
            format!("{} tok", count(*tokens_before_abort)),
        ]),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn five_diagnostic_events_become_one_line_each() {
        let text = |event| execution_warning(&event).unwrap();
        assert_eq!(
            text(Event::ContentFilterHit {
                turn_id: None,
                flow_run_id: None,
                provider: "keyword".into(),
                model: "smart".into(),
                category: "self_harm".into(),
                action: "blocked".into(),
            }),
            "content filter · self_harm · blocked (keyword, smart)"
        );
        assert_eq!(
            text(Event::ContextTruncated {
                turn_id: None,
                flow_run_id: None,
                original_chars: 61_400,
                result_chars: 22_900,
                dropped_chars: 38_500,
                budget_tokens: 8_000,
            }),
            "context cut · 61.4k → 22.9k chars (8k tok budget)"
        );
        assert_eq!(
            text(Event::WatchWarn {
                turn_id: None,
                flow_run_id: None,
                target: "bash b3".into(),
                trigger: "danger".into(),
                message: "No model output\u{1b}[31m for 30s\n".into(),
            }),
            "watch · bash b3 · \"danger\" · No model output for 30s"
        );
        assert_eq!(
            text(Event::AttachmentDegraded {
                turn_id: None,
                flow_run_id: None,
                message_seq: 3,
                part_index: 0,
                file_basename: "diagram.png".into(),
                reason: "invalid_image".into(),
            }),
            "image degraded · diagram.png · invalid_image"
        );
        assert_eq!(
            text(Event::LlmPartialCall {
                turn_id: None,
                flow_run_id: None,
                model: "smart".into(),
                provider: "p".into(),
                tokens_before_abort: 412,
                restart_reason: "l2_course_correct".into(),
            }),
            "partial call · smart · l2_course_correct · 412 tok"
        );
        assert_eq!(count(999_950), "1M");
        assert_eq!(count(999), "999");
        let long = text(Event::WatchWarn {
            turn_id: None,
            flow_run_id: None,
            target: "t".into(),
            trigger: "x".into(),
            message: "m".repeat(500),
        });
        assert_eq!(
            long.chars().count(),
            "watch · t · \"x\" · ".chars().count() + 160
        );
        assert!(long.ends_with('…'));
        assert!(
            execution_warning(&Event::PromptExpired {
                prompt_id: uuid::Uuid::nil()
            })
            .is_none()
        );
    }
}
