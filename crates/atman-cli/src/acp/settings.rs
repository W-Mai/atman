//! ACP settings project the already-bound Atman input controls.

use std::{collections::BTreeMap, io};

use agent_client_protocol::Error;
use atman_runtime::{
    flow_store::FlowRef,
    provider::{ProviderRegistry, ReasoningSelection},
    provider_lifecycle::ProviderLifecycle,
    tools::flow_source::{FlowSourceScope, installed_sources},
    trust::{Theme, TrustMode},
    user_input::{
        controls::{
            DEFAULT_INPUT_MODEL, InputControlSource, InputControlsSnapshot, InputModelControl,
        },
        preference_authority::PreferenceOutcome,
        preferences::PreferenceEdit,
    },
};
use serde_json::Value;
use tokio::sync::Mutex;
use uuid::Uuid;

use super::{invalid, runtime_error};
use crate::peer_repl::acp_host::{Host, Session};

pub(super) mod v1;
pub(super) mod v2;

const MODEL: &str = "model";
const EFFORT: &str = "effort";
const MODE: &str = "mode";
const LOGIN_METHOD: &str = "chatgpt";
const LOGIN_NAME: &str = "Sign in to ChatGPT";
const LOGIN_DESCRIPTION: &str = "Open the browser to connect a ChatGPT account to Atman";

/// Reasoning is selected for the editor's next prompt. Model and mode are durable Session choices.
#[derive(Default)]
pub(super) struct Settings {
    effort: Mutex<Option<ReasoningSelection>>,
}

pub(super) struct Snapshot {
    model: Option<Selection>,
    effort: Option<Selection>,
    mode: Selection,
}

struct Selection {
    current: String,
    choices: Vec<Choice>,
}

struct Choice {
    id: String,
    name: String,
    description: Option<String>,
}

impl Settings {
    pub async fn snapshot(&self, session: &Session) -> Result<Snapshot, Error> {
        let effort = self.effort.lock().await;
        let controls = controls(session, effort.clone(), true).await?;
        Ok(Snapshot::new(controls, selected_model(session)))
    }

    pub async fn set(
        &self,
        session: &Session,
        option: &str,
        value: &str,
    ) -> Result<Snapshot, Error> {
        let mut effort = self.effort.lock().await;
        match option {
            EFFORT => {
                let selected: ReasoningSelection = value.parse().map_err(invalid)?;
                let controls = controls(session, Some(selected.clone()), false).await?;
                if !fits_reasoning(&controls.model, &selected) {
                    return Err(invalid("reasoning choice is unavailable for this model"));
                }
                *effort = Some(selected);
            }
            MODEL | MODE => {
                let current = controls(session, None, false).await?;
                let revisions = current
                    .edit_revisions
                    .ok_or_else(|| runtime_error("current Session settings are unavailable"))?;
                let flow = session.worker.address().clone();
                let instance = flow.instance_id.clone();
                let authorize = move |target: &FlowRef| {
                    if target == &flow {
                        Ok(())
                    } else {
                        Err(io::Error::new(
                            io::ErrorKind::PermissionDenied,
                            "Session settings owner changed",
                        ))
                    }
                };
                let request = Uuid::now_v7();
                let applied = if option == MODEL {
                    session
                        .owner()
                        .set_session_model_preference(
                            instance,
                            request,
                            revisions.model,
                            PreferenceEdit::Model(value.to_owned()),
                            authorize,
                        )
                        .await
                } else {
                    let mode: TrustMode = value.parse().map_err(invalid)?;
                    session
                        .owner()
                        .set_session_trust_mode(
                            instance,
                            request,
                            revisions.trust_mode,
                            mode,
                            authorize,
                        )
                        .await
                }
                .map_err(runtime_error)?;
                if applied != PreferenceOutcome::Applied {
                    return Err(invalid(applied));
                }
                if option == MODEL
                    && let Some(selected) = effort.as_ref()
                {
                    let now = controls(session, Some(selected.clone()), false).await?;
                    if !fits_reasoning(&now.model, selected) {
                        *effort = None;
                    }
                }
            }
            _ => return Err(invalid("unknown session configuration option")),
        }
        let controls = controls(session, effort.clone(), true).await?;
        Ok(Snapshot::new(controls, selected_model(session)))
    }

    pub async fn prompt_effort(&self) -> Option<ReasoningSelection> {
        self.effort.lock().await.clone()
    }

    pub async fn invocation(
        &self,
        session: &Session,
        effort: Option<ReasoningSelection>,
    ) -> Result<BTreeMap<String, Value>, Error> {
        let Some(selected) = effort else {
            return Ok(BTreeMap::new());
        };
        let controls = controls(session, Some(selected.clone()), false).await?;
        if !fits_reasoning(&controls.model, &selected) {
            return Err(invalid(
                "reasoning choice is no longer available for this model",
            ));
        }
        Ok(BTreeMap::from([(
            EFFORT.into(),
            selected.to_string().into(),
        )]))
    }
}

async fn controls(
    session: &Session,
    effort: Option<ReasoningSelection>,
    catalog: bool,
) -> Result<InputControlsSnapshot, Error> {
    // Model observation needs the actual recorded model directory, but not a scheduler.
    session
        .worker
        .context()
        .bind_model_registry(session.config().models().clone())
        .map_err(runtime_error)?;
    InputControlSource::for_flow(session.owner(), &session.worker)
        .await
        .map_err(runtime_error)?
        .snapshot(None, effort, catalog.then(String::new))
        .await
        .map_err(runtime_error)
}

fn selected_model(session: &Session) -> String {
    session
        .worker
        .context()
        .input_preferences()
        .and_then(|preferences| preferences.model)
        .unwrap_or_else(|| DEFAULT_INPUT_MODEL.into())
}

fn fits_reasoning(model: &InputModelControl, selection: &ReasoningSelection) -> bool {
    match model {
        InputModelControl::Ready { reasoning, .. } => {
            reasoning.available
                && (*selection == ReasoningSelection::ProviderDefault
                    || reasoning.choices.contains(selection))
                && reasoning.error.is_none()
        }
        _ => false,
    }
}

impl Snapshot {
    fn new(controls: InputControlsSnapshot, current_model: String) -> Self {
        let mut model_choices: Vec<_> = controls
            .catalog
            .into_iter()
            .flat_map(|catalog| catalog.rows)
            .map(|entry| Choice {
                name: entry.key.clone(),
                description: Some(if entry.alias {
                    format!("{} via {}", entry.model, entry.provider)
                } else {
                    entry.provider
                }),
                id: entry.key,
            })
            .collect();
        let (model, effort) = match controls.model {
            InputModelControl::Ready {
                model,
                provider,
                reasoning,
                ..
            } => {
                if !model_choices.iter().any(|row| row.id == current_model) {
                    model_choices.insert(
                        0,
                        Choice {
                            id: current_model.clone(),
                            name: model,
                            description: Some(provider),
                        },
                    );
                }
                let effort = reasoning.available.then(|| {
                    let mut choices = vec![ReasoningSelection::ProviderDefault];
                    for choice in reasoning.choices {
                        if !choices.contains(&choice) {
                            choices.push(choice);
                        }
                    }
                    let current = reasoning
                        .requested
                        .filter(|selected| choices.contains(selected))
                        .unwrap_or_default();
                    Selection {
                        current: current.to_string(),
                        choices: choices.iter().map(reasoning_choice).collect(),
                    }
                });
                (
                    Some(Selection {
                        current: current_model,
                        choices: model_choices,
                    }),
                    effort,
                )
            }
            _ if !model_choices.is_empty() => {
                if !model_choices.iter().any(|row| row.id == current_model) {
                    model_choices.insert(
                        0,
                        Choice {
                            name: current_model.clone(),
                            id: current_model.clone(),
                            description: Some("The selected model is unavailable".into()),
                        },
                    );
                }
                (
                    Some(Selection {
                        current: current_model,
                        choices: model_choices,
                    }),
                    None,
                )
            }
            _ => (None, None),
        };
        let mode = Selection {
            current: Theme::Default.display(controls.trust.mode).name.into(),
            choices: TrustMode::all().into_iter().map(mode_choice).collect(),
        };
        Self {
            model,
            effort,
            mode,
        }
    }
}

fn mode_choice(mode: TrustMode) -> Choice {
    let display = Theme::Default.display(mode);
    Choice {
        id: display.name.into(),
        name: display.name.into(),
        description: Some(display.description.into()),
    }
}

fn reasoning_choice(selection: &ReasoningSelection) -> Choice {
    let id = selection.to_string();
    let name = match selection {
        ReasoningSelection::ProviderDefault => "Model default".into(),
        ReasoningSelection::Disabled => "Off".into(),
        ReasoningSelection::BudgetTokens { tokens } => format!("{tokens} tokens"),
        _ => id.clone(),
    };
    Choice {
        id,
        name,
        description: None,
    }
}

async fn command_choices(session: &Session) -> Result<Vec<(String, &'static str)>, Error> {
    let directory = session.config().config_dir().to_owned();
    let cwd = session.cwd.clone();
    tokio::task::spawn_blocking(move || {
        installed_sources(Some(&directory), Some(&cwd))
            .into_iter()
            .filter_map(|source| {
                let name = source.path.file_stem()?.to_str()?;
                if name.is_empty() || name.chars().any(|c| c.is_control() || c.is_whitespace()) {
                    return None;
                }
                let description = match source.scope {
                    FlowSourceScope::Project => "Run an installed project Flow",
                    FlowSourceScope::User => "Run an installed user Flow",
                };
                Some((name.to_owned(), description))
            })
            .collect()
    })
    .await
    .map_err(runtime_error)
}

pub(super) async fn browser_login(host: Host, method: &str) -> Result<(), Error> {
    if method != LOGIN_METHOD {
        return Err(invalid("unknown authentication method"));
    }
    let lifecycle = tokio::task::spawn_blocking(move || {
        let config = host.provider_config()?;
        let providers = ProviderRegistry::with_models(config.models().clone());
        Ok::<_, anyhow::Error>(ProviderLifecycle::new(config, providers)?)
    })
    .await
    .map_err(runtime_error)?
    .map_err(runtime_error)?;
    crate::oauth_login::oauth_login::<atman_runtime::providers::codex::CodexProvider>(
        &lifecycle, "ChatGPT",
    )
    .await
    .map_err(|_| Error::auth_required().data("Atman could not complete browser sign-in"))?;
    Ok(())
}
