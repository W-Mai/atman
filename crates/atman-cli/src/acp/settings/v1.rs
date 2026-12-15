pub(in crate::acp) mod legacy;

use agent_client_protocol::{Error, v1::schema};

use super::{
    EFFORT, LOGIN_DESCRIPTION, LOGIN_METHOD, LOGIN_NAME, MODE, MODEL, Selection, Snapshot,
};
use crate::peer_repl::acp_host::Session;

pub(in crate::acp) fn options(snapshot: &Snapshot) -> Vec<schema::SessionConfigOption> {
    use schema::SessionConfigOptionCategory::{Mode, Model, ThoughtLevel};
    let mut options = vec![select(MODE, "Permissions", Mode, &snapshot.mode)];
    if let Some(model) = &snapshot.model {
        options.push(select(MODEL, "Model", Model, model));
    }
    if let Some(effort) = &snapshot.effort {
        options.push(select(EFFORT, "Reasoning", ThoughtLevel, effort));
    }
    options
}

fn select(
    id: &'static str,
    name: &str,
    category: schema::SessionConfigOptionCategory,
    selection: &Selection,
) -> schema::SessionConfigOption {
    let choices: Vec<_> = selection
        .choices
        .iter()
        .map(|choice| {
            schema::SessionConfigSelectOption::new(choice.id.clone(), choice.name.clone())
                .description(choice.description.clone())
        })
        .collect();
    schema::SessionConfigOption::select(id, name, selection.current.clone(), choices)
        .category(category)
}

pub(in crate::acp) fn modes(snapshot: &Snapshot) -> schema::SessionModeState {
    let choices = snapshot
        .mode
        .choices
        .iter()
        .map(|choice| {
            schema::SessionMode::new(choice.id.clone(), choice.name.clone())
                .description(choice.description.clone())
        })
        .collect();
    schema::SessionModeState::new(snapshot.mode.current.clone(), choices)
}

pub(in crate::acp) fn selection(
    request: &schema::SetSessionConfigOptionRequest,
) -> Result<(&str, &str), Error> {
    match &request.value {
        schema::SessionConfigOptionValue::ValueId { value } => Ok((&request.config_id.0, &value.0)),
        _ => Err(super::invalid(
            "Atman session configuration requires a selection ID",
        )),
    }
}

pub(in crate::acp) async fn commands(
    session: &Session,
) -> Result<Vec<schema::AvailableCommand>, Error> {
    Ok(super::command_choices(session)
        .await?
        .into_iter()
        .map(|(name, description)| {
            schema::AvailableCommand::new(name, description).input(
                schema::AvailableCommandInput::Unstructured(schema::UnstructuredCommandInput::new(
                    "Arguments",
                )),
            )
        })
        .collect())
}

pub(in crate::acp) fn auth_method() -> schema::AuthMethod {
    schema::AuthMethod::Agent(
        schema::AuthMethodAgent::new(LOGIN_METHOD, LOGIN_NAME).description(LOGIN_DESCRIPTION),
    )
}
