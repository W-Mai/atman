use std::sync::Arc;

use crate::{Executor, Session, message::Message, value::Value};

const MAX_MESSAGES: usize = 24;
const MAX_MESSAGE_CHARS: usize = 600;

pub async fn maybe_generate_session_name(
    executor: &Executor,
    session: &Arc<Session>,
) -> anyhow::Result<bool> {
    generate_session_name(executor, session, false).await
}

pub async fn force_generate_session_name(
    executor: &Executor,
    session: &Arc<Session>,
) -> anyhow::Result<bool> {
    generate_session_name(executor, session, true).await
}

async fn generate_session_name(
    executor: &Executor,
    session: &Arc<Session>,
    force: bool,
) -> anyhow::Result<bool> {
    let directory = session
        .storage_directory()
        .ok_or_else(|| anyhow::anyhow!("session metadata naming requires persistent storage"))?;
    let meta = crate::session_meta::SessionMeta::load(directory).unwrap_or_default();
    if !force && meta.name_source == crate::session_meta::NameSource::User {
        return Ok(false);
    }
    let title =
        suggest_session_title(executor, session.goal().as_deref(), &session.messages()).await?;
    Ok(crate::session_meta::SessionMeta::set_auto_title_with_force(
        directory, title, force,
    )?)
}

/// Generate a title from captured context without writing Session metadata or flow history.
pub async fn suggest_session_title(
    executor: &Executor,
    goal: Option<&str>,
    messages: &[Message],
) -> anyhow::Result<String> {
    let flow = atman_rt::parse_file(crate::templates::SESSION_NAME_AT)
        .map_err(|error| anyhow::anyhow!("parsing built-in session name flow: {error}"))?;
    let input = naming_input(goal, messages);
    let mut naming_executor = executor.clone();
    naming_executor.events = crate::event::EventSink::new();
    naming_executor.tool_ctx.events = None;
    naming_executor.tool_ctx.session_runtime = None;
    naming_executor.tool_ctx.session_messages = None;
    naming_executor.tool_ctx.session_messages_handle = None;
    naming_executor.tool_ctx.stdout_broadcast = None;
    let value = Box::pin(naming_executor.run(
        &flow,
        "session_name",
        vec![("input".into(), Value::Str(input))],
    ))
    .await
    .map_err(|error| anyhow::anyhow!("running built-in session name flow: {error}"))?;
    let Value::Str(title) = value else {
        anyhow::bail!("session name flow did not return a string");
    };
    Ok(title)
}

pub async fn suggest_catalog_title(
    executor: &Executor,
    goal: Option<&str>,
    messages: &[Message],
) -> anyhow::Result<String> {
    let title = suggest_session_title(executor, goal, messages).await?;
    let title: String = title
        .trim()
        .replace(['\n', '\r'], " ")
        .chars()
        .take(60)
        .collect();
    anyhow::ensure!(
        !title.is_empty(),
        "the model returned an empty session name"
    );
    Ok(title)
}

fn naming_input(goal: Option<&str>, messages: &[Message]) -> String {
    let start = messages.len().saturating_sub(MAX_MESSAGES);
    let mut input = format!(
        "Goal:\n{}\n\nRecent conversation:\n",
        goal.unwrap_or_default()
    );
    for message in &messages[start..] {
        let text: String = message
            .text_concat()
            .chars()
            .take(MAX_MESSAGE_CHARS)
            .collect();
        if !text.trim().is_empty() {
            input.push_str(message.role.as_str());
            input.push_str(": ");
            input.push_str(&text);
            input.push('\n');
        }
    }
    input
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::message::Message;

    #[test]
    fn naming_input_uses_goal_and_recent_messages() {
        let session = Session::open_ephemeral();
        session.set_goal(Some("Ship session naming".into()));
        session.append_message(
            Message::user_text(crate::event::TurnId::now(), "Fix switcher"),
            None,
        );
        let input = naming_input(session.goal().as_deref(), &session.messages());
        assert!(input.contains("Ship session naming"));
        assert!(input.contains("user: Fix switcher"));
    }
}
