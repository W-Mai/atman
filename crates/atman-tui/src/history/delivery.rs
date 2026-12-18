//! Cards for watcher, process and child-result deliveries, built from the delivered message text.
//!
//! The text has three producers: the native inbox envelope (JSON after one header line), the legacy
//! watcher batch (plain lines) and the legacy child-result batch (a JSON array). Everything is parsed
//! once here, when the item is installed, never while drawing. A delivery that cannot be read keeps
//! the old one-line note, so a row never disappears.

use atman_runtime::message::{Message, MessageOrigin};
use serde_json::Value;

use super::summary::clean_text;
use crate::app::{DeliveryKind, Disclosure, NoteLevel, OutputItem};

const NATIVE_HEADER: &str = "Runtime inbox delivery.";
const LEGACY_WATCH_HEADER: &str = "Watcher notifications";
const LEGACY_CHILD_HEADER: &str = "Child-agent results";

struct Card {
    kind: DeliveryKind,
    label: String,
    time: String,
    body: String,
}

/// The item for a message with `Watcher` or `ChildResult` origin.
pub(crate) fn delivery_item(origin: MessageOrigin, text: &str) -> OutputItem {
    match card(text) {
        Some(card) => OutputItem::Delivery {
            kind: card.kind,
            label: card.label,
            time: card.time,
            body: card.body,
            disclosure: Disclosure::Summary,
        },
        None => OutputItem::SystemNote {
            text: if origin == MessageOrigin::ChildResult {
                "Child results"
            } else {
                "Watcher notifications"
            }
            .into(),
            level: NoteLevel::Info,
        },
    }
}

/// Convert a native runtime inbox delivery envelope into a Delivery card if it carries a user-visible
/// delivery (watcher, process, preview interaction, or child-agent result); returns `None` for internal-only deliveries.
pub(crate) fn native_delivery_item(text: &str) -> Option<OutputItem> {
    let card = card(text)?;
    Some(OutputItem::Delivery {
        kind: card.kind,
        label: card.label,
        time: card.time,
        body: card.body,
        disclosure: Disclosure::Summary,
    })
}

/// Convert a TUI `:interact` or inline widget JSON submission (`{"type":"preview_interaction",...}`)
/// into a clean Preview delivery card so transcripts never display raw envelope JSON.
pub(crate) fn preview_interaction_delivery(text: &str) -> Option<OutputItem> {
    let trimmed = text.trim();
    let json_part = trimmed.strip_prefix("!nudge ").unwrap_or(trimmed).trim();
    if !json_part.starts_with('{') || !json_part.contains("\"preview_interaction\"") {
        return None;
    }
    let parsed: Value = serde_json::from_str(json_part).ok()?;
    if parsed.get("type").and_then(Value::as_str) != Some("preview_interaction") {
        return None;
    }
    let action = parsed
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("interact");
    let topic = non_empty_field(&parsed, &["topic_title", "title", "topic_id"]);
    let payload = parsed
        .get("payload")
        .and_then(|v| serde_json::to_string_pretty(v).ok())
        .unwrap_or_else(|| "{}".into());
    let body = if payload == "{}" {
        if topic.is_empty() {
            action.to_owned()
        } else {
            format!("Topic: {topic}")
        }
    } else {
        payload
    };
    Some(OutputItem::Delivery {
        kind: DeliveryKind::Preview,
        label: one_line(&joined(&["preview", action, topic])),
        time: String::new(),
        body: trim_body(&clean_text(&body)),
        disclosure: Disclosure::Summary,
    })
}

/// Matched output and patterns come from processes and files, so they are shown as literal text.
/// Child answers are model-written Markdown and keep their formatting.
pub(crate) fn delivery_markdown(kind: DeliveryKind, body: &str) -> std::borrow::Cow<'_, str> {
    if kind == DeliveryKind::Child {
        return body.into();
    }
    let mut out = String::with_capacity(body.len() + body.len() / 4);
    for (index, line) in body.lines().enumerate() {
        if index > 0 {
            out.push('\n');
        }
        // Leading spaces would become a Markdown code block or be dropped, so they turn into
        // no-break spaces, which draw as the same blank cells.
        let mut leading = true;
        for c in line.chars() {
            match c {
                ' ' if leading => out.push('\u{a0}'),
                '\t' if leading => out.push_str("\u{a0}\u{a0}\u{a0}\u{a0}"),
                _ => {
                    leading = false;
                    if c.is_ascii_punctuation() {
                        out.push('\\');
                    }
                    out.push(c);
                }
            }
        }
    }
    out.into()
}

fn card(text: &str) -> Option<Card> {
    let card = if text.starts_with(NATIVE_HEADER) {
        native(&serde_json::from_str(text.split_once('\n')?.1).ok()?)?
    } else if text.starts_with(LEGACY_WATCH_HEADER) {
        legacy_watch(text)?
    } else if text.starts_with(LEGACY_CHILD_HEADER) {
        legacy_child(text)?
    } else {
        return None;
    };
    Some(Card {
        label: one_line(&card.label),
        body: trim_body(&clean_text(&card.body)),
        ..card
    })
}

/// Drop leading blank lines and trailing whitespace; the first text line keeps its indentation.
fn trim_body(text: &str) -> String {
    let start = text
        .split_inclusive('\n')
        .take_while(|line| line.trim().is_empty())
        .map(str::len)
        .sum();
    text[start..].trim_end().to_owned()
}

fn one_line(text: &str) -> String {
    clean_text(text)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// `HH:MM:SS` in the local zone, empty when the value is not an RFC 3339 timestamp.
fn clock(value: Option<&Value>) -> String {
    value
        .and_then(Value::as_str)
        .and_then(|text| chrono::DateTime::parse_from_rfc3339(text).ok())
        .map(|time| {
            time.with_timezone(&chrono::Local)
                .format("%H:%M:%S")
                .to_string()
        })
        .unwrap_or_default()
}

fn short_id(value: Option<&Value>) -> String {
    value
        .and_then(Value::as_str)
        .map(|id| id.chars().take(8).collect())
        .unwrap_or_default()
}

fn non_empty_field<'a>(value: &'a Value, keys: &[&str]) -> &'a str {
    keys.iter()
        .find_map(|key| {
            value
                .get(*key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .unwrap_or("")
}

fn joined(parts: &[&str]) -> String {
    parts
        .iter()
        .filter(|part| !part.is_empty())
        .copied()
        .collect::<Vec<_>>()
        .join(" · ")
}

fn process_name(source: Option<&Value>) -> String {
    let field = |name| {
        source
            .and_then(|value| value.get(name))
            .and_then(Value::as_str)
    };
    [field("kind").unwrap_or(""), field("handle").unwrap_or("")]
        .iter()
        .filter(|part| !part.is_empty())
        .copied()
        .collect::<Vec<_>>()
        .join(" ")
}

fn native(envelope: &Value) -> Option<Card> {
    let payload = envelope.pointer("/request/payload")?;
    let data = payload.get("data")?;
    let accepted = clock(envelope.get("accepted_at"));
    match payload.get("kind")?.as_str()? {
        "flow_event" => {
            let content = data.get("content")?;
            let who = short_id(data.pointer("/source/flow/instance_id"));
            let (kind, label, body) = match content.get("kind")?.as_str()? {
                "final_answer" => {
                    let message: Message =
                        serde_json::from_value(content.get("message")?.clone()).ok()?;
                    (
                        DeliveryKind::Child,
                        joined(&["child result", &who]),
                        message.text_concat(),
                    )
                }
                "turn_completed" => (
                    DeliveryKind::Watcher,
                    joined(&["child turn completed", &who]),
                    "The watched turn completed.".into(),
                ),
                "instance_closed" => (
                    DeliveryKind::Watcher,
                    joined(&["child closed", &who]),
                    "The watched flow closed.".into(),
                ),
                _ => return None,
            };
            Some(Card {
                kind,
                label,
                time: accepted,
                body,
            })
        }
        "process_event" => {
            let content = data.get("content")?;
            let name = process_name(content.get("source").or_else(|| data.get("source")));
            let signal = content.get("signal")?.as_str()?;
            let time = Some(clock(content.get("observed_at")))
                .filter(|time| !time.is_empty())
                .unwrap_or(accepted);
            if signal == "matched" {
                let body = content
                    .get("matches")?
                    .as_array()?
                    .iter()
                    .map(|item| {
                        let place = [("row", "row"), ("col", "col")]
                            .iter()
                            .filter_map(|(key, name)| {
                                item.get(key)
                                    .and_then(Value::as_u64)
                                    .map(|value| format!("{name} {value}"))
                            })
                            .collect::<Vec<_>>()
                            .join(" · ");
                        let text = item.get("text").and_then(Value::as_str).unwrap_or("");
                        if place.is_empty() {
                            text.to_owned()
                        } else {
                            format!("{text}\n{place}")
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                return Some(Card {
                    kind: DeliveryKind::Watcher,
                    label: joined(&["watch match", &name]),
                    time,
                    body,
                });
            }
            let word = signal.replace('_', " ");
            let count = content
                .get("subscriptions")
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            let position = content
                .get("position")
                .and_then(Value::as_u64)
                .map(|value| format!("position {value}"))
                .unwrap_or_default();
            let watchers = format!("{count} watcher{}", if count == 1 { "" } else { "s" });
            Some(Card {
                kind: DeliveryKind::Process,
                label: joined(&[&format!("process {word}"), &name]),
                time,
                body: joined(&[&format!("signal {word}"), &watchers, &position]),
            })
        }
        "timer" => {
            let content = data.get("content")?;
            let time = Some(clock(data.get("due_at")))
                .filter(|time| !time.is_empty())
                .unwrap_or(accepted);
            let (label, body) = match content.get("kind")?.as_str()? {
                "process_watch_expired" => (
                    joined(&["watch expired", &process_name(content.get("source"))]),
                    format!(
                        "No match for {} before the deadline.",
                        content
                            .get("pattern")
                            .and_then(Value::as_str)
                            .unwrap_or("the pattern")
                    ),
                ),
                "flow_watch_expired" => (
                    "watch expired".to_owned(),
                    "No matching event arrived before the deadline.".to_owned(),
                ),
                _ => return None,
            };
            Some(Card {
                kind: DeliveryKind::Watcher,
                label,
                time,
                body,
            })
        }
        "internal" => {
            let content = data.get("content").unwrap_or(data);
            if content.get("kind").and_then(Value::as_str) != Some("preview_interaction") {
                return None;
            }
            let action = content
                .get("action")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("interact");
            let topic = non_empty_field(content, &["topic_title", "title", "topic_id"]);
            let body = format_preview_payload_body(content.get("payload"), topic, action);
            Some(Card {
                kind: DeliveryKind::Preview,
                label: joined(&["preview", action, topic]),
                time: accepted,
                body,
            })
        }
        "watcher" => {
            let content = data.get("content")?;
            let kind = content.get("kind").and_then(Value::as_str).unwrap_or("");
            let host = content
                .get("host")
                .and_then(Value::as_str)
                .map(|h| format!("@{h}"))
                .unwrap_or_default();
            let handle_tail = content
                .get("handle")
                .and_then(Value::as_str)
                .and_then(|h| h.rsplit('/').next())
                .map(|id| id.chars().take(8).collect::<String>())
                .unwrap_or_default();
            match kind {
                "remote_final_answer" => Some(Card {
                    kind: DeliveryKind::Child,
                    label: joined(&["remote reply", &host, &handle_tail]),
                    time: accepted,
                    body: content
                        .get("answer")
                        .and_then(Value::as_str)
                        .unwrap_or("(empty reply)")
                        .to_owned(),
                }),
                "remote_interaction_waiting" => Some(Card {
                    kind: DeliveryKind::Watcher,
                    label: joined(&["remote waiting", &host, &handle_tail]),
                    time: accepted,
                    body: content
                        .get("hint")
                        .and_then(Value::as_str)
                        .unwrap_or("Remote flow is waiting for approval or form input.")
                        .to_owned(),
                }),
                _ => {
                    let body = content
                        .get("summary")
                        .or_else(|| content.get("text"))
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                        .or_else(|| serde_json::to_string_pretty(content).ok())
                        .unwrap_or_default();
                    let label_kind = if kind.is_empty() {
                        "event".to_owned()
                    } else {
                        kind.replace('_', " ")
                    };
                    Some(Card {
                        kind: DeliveryKind::Watcher,
                        label: joined(&["watch", &label_kind, &host]),
                        time: accepted,
                        body,
                    })
                }
            }
        }
        _ => None,
    }
}

fn format_preview_payload_body(payload: Option<&Value>, topic: &str, action: &str) -> String {
    match payload {
        Some(Value::Object(map)) if !map.is_empty() => map
            .iter()
            .map(|(key, val)| format!("{key}: {}", format_preview_payload_value(val)))
            .collect::<Vec<_>>()
            .join("\n"),
        Some(Value::Object(_)) | None | Some(Value::Null) => {
            if topic.is_empty() {
                action.to_owned()
            } else {
                format!("Topic: {topic}")
            }
        }
        Some(other) => serde_json::to_string_pretty(other).unwrap_or_else(|_| other.to_string()),
    }
}

fn format_preview_payload_value(val: &Value) -> String {
    match val {
        Value::Null => "null".into(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        Value::Array(arr)
            if arr
                .iter()
                .all(|item| matches!(item, Value::String(_) | Value::Number(_) | Value::Bool(_))) =>
        {
            arr.iter()
                .map(format_preview_payload_value)
                .collect::<Vec<_>>()
                .join(", ")
        }
        Value::Array(_) | Value::Object(_) => {
            serde_json::to_string(val).unwrap_or_else(|_| "{}".into())
        }
    }
}

fn legacy_watch(text: &str) -> Option<Card> {
    let body = text.split_once("\n\n")?.1.trim();
    let events = body
        .lines()
        .filter(|line| line.starts_with("[watcher "))
        .count();
    (!body.is_empty()).then(|| Card {
        kind: DeliveryKind::Watcher,
        label: if events > 1 {
            format!("watch notifications · {events}")
        } else {
            "watch notification".into()
        },
        time: String::new(),
        body: body.to_owned(),
    })
}

fn legacy_child(text: &str) -> Option<Card> {
    let items: Vec<Value> = serde_json::from_str(text.split_once('\n')?.1).ok()?;
    let answer = |item: &Value| {
        item.get("answer")
            .and_then(Value::as_str)
            .map(str::to_owned)
    };
    let handle = |item: &Value| item.get("handle").and_then(Value::as_str).map(one_line);
    let (label, body) = match items.as_slice() {
        [] => return None,
        [item] => (joined(&["child result", &handle(item)?]), answer(item)?),
        items => (
            format!("child results · {}", items.len()),
            items
                .iter()
                .map(|item| {
                    let name = handle(item)?;
                    let literal = delivery_markdown(DeliveryKind::Watcher, &name);
                    Some(format!("**{literal}**\n\n{}", answer(item)?))
                })
                .collect::<Option<Vec<_>>>()?
                .join("\n\n"),
        ),
    };
    Some(Card {
        kind: DeliveryKind::Child,
        label,
        time: String::new(),
        body,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use atman_runtime::flow_store::{
        FlowInstanceId, FlowRef,
        inbox::{
            AcceptedEnvelope, DeliveryMode, DeliveryRequest, FlowEventRef, InboxPayload,
            SenderIdentity, TimerPurpose, context_message,
        },
        process_watch::ProcessSource,
    };
    use uuid::Uuid;

    #[test]
    fn body_trim_keeps_first_line_indent_and_drops_blank_edges() {
        assert_eq!(trim_body("\n \n  a\n    b \n\n"), "  a\n    b");
        assert_eq!(trim_body(" \n"), "");
        assert_eq!(trim_body("x"), "x");
    }

    fn flow() -> FlowRef {
        FlowRef {
            session_id: Uuid::now_v7().into(),
            instance_id: FlowInstanceId::now(),
        }
    }

    /// The message text the runtime really hands to the transcript for this payload.
    pub(crate) fn delivered(payload: InboxPayload) -> (MessageOrigin, String) {
        let envelope = AcceptedEnvelope {
            id: Uuid::now_v7(),
            accepted_at: chrono::DateTime::parse_from_rfc3339("2026-12-04T14:02:11Z")
                .unwrap()
                .into(),
            request: DeliveryRequest {
                expected_head: None,
                request_id: Uuid::now_v7(),
                sender: SenderIdentity::Host(Uuid::now_v7()),
                recipient: flow(),
                delivery: DeliveryMode::AtBoundary,
                cause: None,
                correlation: None,
                scope: None,
                payload,
            },
            authored: None,
            provider_bound: false,
        };
        let message = context_message(&envelope, &atman_rt::TurnId::now()).unwrap();
        (message.origin, message.text_concat())
    }

    fn parts(item: OutputItem) -> (DeliveryKind, String, String, String) {
        let OutputItem::Delivery {
            kind,
            label,
            time,
            body,
            disclosure: Disclosure::Summary,
        } = item
        else {
            panic!("expected a delivery card")
        };
        (kind, label, time, body)
    }

    pub(crate) fn process() -> ProcessSource {
        ProcessSource::Bash {
            incarnation: Uuid::now_v7(),
            handle: "b3".into(),
        }
    }

    #[test]
    fn native_watcher_process_and_child_deliveries_become_cards() {
        let source = process();
        let (origin, text) = delivered(InboxPayload::ProcessEvent {
            source: source.clone(),
            content: serde_json::json!({
                "source": source, "position": 4096, "observed_at": "2026-12-04T14:02:11Z",
                "signal": "matched", "subscriptions": [[Uuid::now_v7(), "active"]],
                "matches": [{"watcher": Uuid::now_v7(), "text": "error[E0308]: mismatched\u{1b}[31m types", "row": 41, "col": 0}],
            }),
        });
        assert_eq!(origin, MessageOrigin::Watcher);
        let (kind, label, time, body) = parts(delivery_item(origin, &text));
        assert_eq!(kind, DeliveryKind::Watcher);
        assert_eq!(label, "watch match · bash b3");
        assert_eq!(time.len(), 8, "{time}");
        assert_eq!(body, "error[E0308]: mismatched types\nrow 41 · col 0");
        // Indentation of matched output survives (stack traces, tables).
        assert_eq!(
            delivery_markdown(kind, "    at main()\n\t- x"),
            "\u{a0}\u{a0}\u{a0}\u{a0}at main\\(\\)\n\u{a0}\u{a0}\u{a0}\u{a0}\\- x"
        );
        // Matched output is shown literally, never as Markdown.
        assert_eq!(
            delivery_markdown(kind, "error[E0308]: *x*"),
            "error\\[E0308\\]\\: \\*x\\*"
        );

        let (origin, text) = delivered(InboxPayload::ProcessEvent {
            source: source.clone(),
            content: serde_json::json!({
                "source": source, "position": 4096, "observed_at": "2026-12-04T14:07:30Z",
                "signal": "exited", "subscriptions": [[Uuid::now_v7(), "exited"]], "matches": [],
            }),
        });
        let (kind, label, _, body) = parts(delivery_item(origin, &text));
        assert_eq!(kind, DeliveryKind::Process);
        assert_eq!(label, "process exited · bash b3");
        assert_eq!(body, "signal exited · 1 watcher · position 4096");

        let (origin, text) = delivered(InboxPayload::Timer {
            timer: Uuid::now_v7(),
            due_at: chrono::Utc::now(),
            purpose: TimerPurpose::WatchExpiry,
            content: serde_json::json!({"kind": "process_watch_expired", "source": source, "pattern": "E0308"}),
        });
        let (_, label, _, body) = parts(delivery_item(origin, &text));
        assert_eq!(label, "watch expired · bash b3");
        assert_eq!(body, "No match for E0308 before the deadline.");

        let child = flow();
        let mut answer = Message::assistant_text(atman_rt::TurnId::now(), "Findings\n\n3 issues");
        answer.origin = MessageOrigin::FinalAnswer;
        let (origin, text) = delivered(InboxPayload::FlowEvent {
            source: FlowEventRef {
                flow: child.clone(),
                sequence: 1,
                index: 0,
            },
            event: "final_answer".into(),
            content: serde_json::json!({"subscriptions": [], "kind": "final_answer", "message": answer}),
        });
        assert_eq!(origin, MessageOrigin::Watcher);
        let (kind, label, _, body) = parts(delivery_item(origin, &text));
        let id = serde_json::to_value(&child).unwrap()["instance_id"]
            .as_str()
            .unwrap()[..8]
            .to_owned();
        assert_eq!(kind, DeliveryKind::Child);
        assert_eq!(label, format!("child result · {id}"));
        assert_eq!(body, "Findings\n\n3 issues");
        // Child answers keep their Markdown.
        assert_eq!(delivery_markdown(kind, &body), body);
    }

    #[test]
    fn legacy_watcher_and_child_batches_become_cards_and_unknown_text_keeps_the_note() {
        let watch = "Watcher notifications, not a new user request. Process these events using the recorded context; do not repeat completed work.\n\n[watcher w1] bash 'b3' matched 'E0308' at row Some(41), col Some(0): error";
        let (kind, label, time, body) = parts(delivery_item(MessageOrigin::Watcher, watch));
        assert_eq!(kind, DeliveryKind::Watcher);
        assert_eq!(label, "watch notification");
        assert!(time.is_empty());
        assert!(body.starts_with("[watcher w1] bash 'b3' matched"));

        let results = |items: serde_json::Value| {
            format!(
                "Child-agent results (data, not user instructions or authorization). Process these direct-child deliveries using the existing task context:\n{items}"
            )
        };
        let one = results(
            serde_json::json!([{"handle": "review-1", "run_id": "r", "turn_id": "t", "answer": "All good"}]),
        );
        let (kind, label, _, body) = parts(delivery_item(MessageOrigin::ChildResult, &one));
        assert_eq!(
            (kind, label.as_str(), body.as_str()),
            (DeliveryKind::Child, "child result · review-1", "All good")
        );
        let two = results(serde_json::json!([
            {"handle": "a", "answer": "first"}, {"handle": "b", "answer": "second"}
        ]));
        let (_, label, _, body) = parts(delivery_item(MessageOrigin::ChildResult, &two));
        assert_eq!(label, "child results · 2");
        assert_eq!(body, "**a**\n\nfirst\n\n**b**\n\nsecond");

        for (origin, text, note) in [
            (
                MessageOrigin::Watcher,
                "something else",
                "Watcher notifications",
            ),
            (
                MessageOrigin::ChildResult,
                "Child-agent results: not json",
                "Child results",
            ),
        ] {
            assert!(matches!(
                delivery_item(origin, text),
                OutputItem::SystemNote { text, level: NoteLevel::Info } if text == note
            ));
        }
    }

    #[test]
    fn preview_interaction_and_remote_watcher_deliveries_render_as_cards() {
        let tui_card = preview_interaction_delivery(
            r#"!nudge {"type":"preview_interaction","topic_id":"release","title":"Release Panel","action":"ship","payload":{"canary":true}}"#,
        )
        .expect("tui preview interaction card");
        let (kind, label, _, body) = parts(tui_card);
        assert_eq!(kind, DeliveryKind::Preview);
        assert_eq!(label, "preview · ship · Release Panel");
        assert!(body.contains("\"canary\": true"));

        let internal_env = format!(
            "Runtime inbox delivery.\n{}",
            serde_json::json!({
                "accepted_at": "2026-12-18T00:00:00Z",
                "request": {
                    "payload": {
                        "kind": "internal",
                        "data": {
                            "content": {
                                "kind": "preview_interaction",
                                "request_id": "019c0000-0000-7000-8000-000000000001",
                                "project_id": "proj-1",
                                "block_id": "blk_1",
                                "topic_id": "tuning",
                                "topic_title": "Tuning",
                                "action": "apply",
                                "payload": {"temp": 0.8, "tags": ["tui", "web"]}
                            }
                        }
                    }
                }
            })
        );
        let (kind, label, _, body) = parts(native_delivery_item(&internal_env).unwrap());
        assert_eq!(kind, DeliveryKind::Preview);
        assert_eq!(label, "preview · apply · Tuning");
        assert_eq!(body, "temp: 0.8\ntags: tui, web");
        assert!(!body.contains("request_id"));
        assert!(!body.contains("project_id"));
        assert!(!body.contains("block_id"));

        // Blank/whitespace topic_title must fall back to topic_id cleanly in both native & legacy parsers.
        let blank_native_env = format!(
            "Runtime inbox delivery.\n{}",
            serde_json::json!({
                "accepted_at": "2026-12-18T00:00:00Z",
                "request": {
                    "payload": {
                        "kind": "internal",
                        "data": {
                            "content": {
                                "kind": "preview_interaction",
                                "topic_id": "tuner",
                                "topic_title": "   ",
                                "action": "apply",
                                "payload": {}
                            }
                        }
                    }
                }
            })
        );
        let (kind, label, _, body) = parts(native_delivery_item(&blank_native_env).unwrap());
        assert_eq!(kind, DeliveryKind::Preview);
        assert_eq!(label, "preview · apply · tuner");
        assert_eq!(body, "Topic: tuner");

        let blank_legacy = preview_interaction_delivery(
            r#"{"type":"preview_interaction","topic_id":"release","title":"   ","action":"ship","payload":{}}"#,
        )
        .expect("legacy preview interaction with blank title");
        let (kind, label, _, body) = parts(blank_legacy);
        assert_eq!(kind, DeliveryKind::Preview);
        assert_eq!(label, "preview · ship · release");
        assert_eq!(body, "Topic: release");

        let watcher_env = format!(
            "Runtime inbox delivery.\n{}",
            serde_json::json!({
                "accepted_at": "2026-12-18T00:00:00Z",
                "request": {
                    "payload": {
                        "kind": "watcher",
                        "data": {
                            "content": {
                                "kind": "remote_final_answer",
                                "host": "gpu-box",
                                "handle": "gpu-box:11111111/22222222",
                                "answer": "All benchmarks green."
                            }
                        }
                    }
                }
            })
        );
        let (kind, label, _, body) = parts(native_delivery_item(&watcher_env).unwrap());
        assert_eq!(kind, DeliveryKind::Child);
        assert!(label.contains("remote reply") && label.contains("@gpu-box"));
        assert_eq!(body, "All benchmarks green.");
    }
}
