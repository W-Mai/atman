use atman_proto::hosts::{
    HostSettingsPage, HostSettingsSection as Section, ReadHostSettingsRequest,
};

use super::{
    Action, HubRequest,
    page::{Row, RowKey},
};
use crate::control::RemoteHost;

mod definition;
pub use definition::{HostDefinitionSelection, SaveHostDefinition};
mod mcp;
pub use mcp::{HostMcpSelection, SaveHostMcp};
mod media;
pub use media::{HostMediaSelection, SaveHostMedia};
mod provider;
pub use provider::{HostProviderSelection, SaveHostProvider};
mod account;
pub use account::{HostAccountSelection, SaveHostAccount};
mod login;
pub use login::{HostLoginSource, StartHostLogin};

pub(super) enum SettingsEditor {
    Model(Box<definition::DefinitionEditor>),
    Mcp(Box<mcp::McpEditor>),
    Media(Box<media::MediaEditor>),
    Provider(Box<provider::ProviderEditor>),
    Account(Box<account::Editor>),
    Login(Box<login::Editor>),
}

impl SettingsEditor {
    pub fn definition(source: HostDefinitionSelection) -> Self {
        Self::Model(Box::new(definition::DefinitionEditor::new(source)))
    }

    pub fn mcp(source: HostMcpSelection) -> Self {
        Self::Mcp(Box::new(mcp::McpEditor::new(source)))
    }

    pub fn media(source: HostMediaSelection) -> Self {
        Self::Media(Box::new(media::MediaEditor::new(source)))
    }

    pub fn provider(source: HostProviderSelection) -> Self {
        Self::Provider(Box::new(provider::ProviderEditor::new(source)))
    }

    pub fn account(source: HostAccountSelection) -> Self {
        Self::Account(Box::new(account::Editor::new(source)))
    }

    pub fn login(source: HostLoginSource) -> Self {
        Self::Login(Box::new(login::Editor::new(source)))
    }

    pub fn cancel_login(&self) {
        if let Self::Login(editor) = self {
            editor.cancel();
        }
    }

    pub fn key(&mut self, key: crate::keys::KeyAction) -> Action {
        match self {
            Self::Model(editor) => editor.key(key),
            Self::Mcp(editor) => editor.key(key),
            Self::Media(editor) => editor.key(key),
            Self::Provider(editor) => editor.key(key),
            Self::Account(editor) => editor.key(key),
            Self::Login(editor) => editor.key(key),
        }
    }

    pub fn paste(&mut self, value: &str) {
        match self {
            Self::Model(editor) => editor.paste(value),
            Self::Mcp(editor) => editor.paste(value),
            Self::Media(editor) => editor.paste(value),
            Self::Provider(editor) => editor.paste(value),
            Self::Account(_) => {}
            Self::Login(editor) => editor.paste(value),
        }
    }

    pub fn mouse(&mut self, event: crossterm::event::MouseEvent) -> Action {
        match self {
            Self::Model(editor) => editor.mouse(event),
            Self::Mcp(editor) => editor.mouse(event),
            Self::Media(editor) => editor.mouse(event),
            Self::Provider(editor) => editor.mouse(event),
            Self::Account(editor) => editor.mouse(event),
            Self::Login(editor) => editor.mouse(event),
        }
    }

    pub fn render(
        &mut self,
        frame: &mut ratatui::Frame,
        area: ratatui::layout::Rect,
        pending: bool,
        error: Option<&str>,
    ) {
        match self {
            Self::Model(editor) => editor.render(frame, area, pending, error),
            Self::Mcp(editor) => editor.render(frame, area, pending, error),
            Self::Media(editor) => editor.render(frame, area, pending, error),
            Self::Provider(editor) => editor.render(frame, area, pending, error),
            Self::Account(editor) => editor.render(frame, area, pending, error),
            Self::Login(editor) => editor.render(frame, area, pending, error),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SettingsHost {
    Local,
    Remote(RemoteHost),
}

impl SettingsHost {
    fn label(&self) -> &str {
        match self {
            Self::Local => "Local",
            Self::Remote(host) => &host.alias,
        }
    }
}

pub enum SettingsPage {
    Hosts(Vec<(String, Result<RemoteHost, String>)>),
    Sections {
        host: SettingsHost,
    },
    Catalog {
        host: SettingsHost,
        request: ReadHostSettingsRequest,
        page: HostSettingsPage,
    },
}

impl SettingsPage {
    pub(super) fn title(&self) -> &str {
        match self {
            Self::Hosts(_) => "Hosts",
            Self::Sections { host } | Self::Catalog { host, .. } => host.label(),
        }
    }

    pub(super) fn first(&self) -> HubRequest {
        match self {
            Self::Hosts(_) => HubRequest::SettingsHosts,
            Self::Sections { host } => HubRequest::SettingsHost(host.clone()),
            Self::Catalog { host, request, .. } => HubRequest::SettingsCatalog {
                host: host.clone(),
                request: ReadHostSettingsRequest {
                    offset: 0,
                    ..request.clone()
                },
            },
        }
    }

    pub(super) fn back(&self) -> Action {
        match self {
            Self::Hosts(_) => Action::Close,
            Self::Sections { .. } => Action::Load(HubRequest::SettingsHosts),
            Self::Catalog { host, .. } => Action::Load(HubRequest::SettingsHost(host.clone())),
        }
    }

    pub(super) fn total(&self) -> usize {
        match self {
            Self::Hosts(hosts) => hosts.len() + 1,
            Self::Sections { .. } => 5,
            Self::Catalog { page, .. } => counts(page).1,
        }
    }

    pub(super) fn next(&self) -> Option<HubRequest> {
        let Self::Catalog {
            host,
            request,
            page,
        } = self
        else {
            return None;
        };
        let (shown, total) = counts(page);
        let offset = request.offset.saturating_add(shown);
        (shown != 0 && offset < total).then(|| HubRequest::SettingsCatalog {
            host: host.clone(),
            request: ReadHostSettingsRequest {
                offset,
                ..request.clone()
            },
        })
    }

    pub(super) fn rows(&self) -> Vec<Row> {
        let item = |name: String, detail: String, action| Row {
            key: RowKey::Setting(name.clone()),
            title: name,
            detail,
            action,
        };
        match self {
            Self::Hosts(hosts) => std::iter::once(item(
                "Local".into(),
                String::new(),
                Action::Load(HubRequest::SettingsHost(SettingsHost::Local)),
            ))
            .chain(hosts.iter().map(|(alias, result)| match result {
                Ok(host) => item(
                    alias.clone(),
                    String::new(),
                    Action::Load(HubRequest::SettingsHost(SettingsHost::Remote(host.clone()))),
                ),
                Err(message) => item(
                    alias.clone(),
                    format!("{message} · Enter to retry"),
                    Action::Load(HubRequest::SettingsHosts),
                ),
            }))
            .collect(),
            Self::Sections { host } => [
                (Section::Providers, "Providers"),
                (Section::Models, "Models"),
                (Section::Aliases, "Aliases"),
                (Section::Mcp, "MCP servers"),
                (Section::Media, "Media generation"),
            ]
            .into_iter()
            .map(|(section, label)| {
                item(
                    label.into(),
                    String::new(),
                    Action::Load(HubRequest::SettingsCatalog {
                        host: host.clone(),
                        request: ReadHostSettingsRequest {
                            section,
                            query: String::new(),
                            offset: 0,
                        },
                    }),
                )
            })
            .collect(),
            Self::Catalog {
                host,
                request,
                page,
            } => match page {
                HostSettingsPage::Providers { catalog } => {
                    let edit = |original, kind, options| {
                        Action::EditHostProvider(Box::new(HostProviderSelection {
                            host: host.clone(),
                            read: request.clone(),
                            scope: catalog.scope.clone(),
                            revision: catalog.revision.clone(),
                            original,
                            kind,
                            options,
                            types: catalog.types.clone(),
                        }))
                    };
                    let default = catalog
                        .types
                        .iter()
                        .find(|kind| *kind == "openai-compat")
                        .or_else(|| catalog.types.first())
                        .cloned()
                        .unwrap_or_default();
                    [
                        item(
                            "New provider".into(),
                            String::new(),
                            edit(None, default, None),
                        ),
                        item(
                            "Sign in with ChatGPT".into(),
                            String::new(),
                            Action::EditHostLogin(Box::new(HostLoginSource {
                                host: host.clone(),
                                scope: catalog.scope.clone(),
                                read: request.clone(),
                            })),
                        ),
                    ]
                    .into_iter()
                    .chain(catalog.rows.iter().map(|row| {
                        item(
                            row.name.clone(),
                            format!("{} · {}", row.kind, row.status),
                            if let Some(account) = &row.account {
                                Action::EditHostAccount(Box::new(HostAccountSelection {
                                    host: host.clone(),
                                    read: request.clone(),
                                    scope: catalog.scope.clone(),
                                    name: row.name.clone(),
                                    account: account.clone(),
                                }))
                            } else if let Some(options) = &row.options {
                                edit(
                                    Some(row.name.clone()),
                                    row.kind.clone(),
                                    Some(options.clone()),
                                )
                            } else {
                                Action::None
                            },
                        )
                    }))
                    .collect()
                }
                HostSettingsPage::Models { catalog } => {
                    let edit = |original, model, options| {
                        Action::EditHostDefinition(Box::new(HostDefinitionSelection {
                            host: host.clone(),
                            request: request.clone(),
                            scope: catalog.scope.clone(),
                            revision: catalog.revision.clone(),
                            original,
                            model,
                            options: Some(options),
                        }))
                    };
                    let default = atman_proto::model_definitions::DefinitionOptions {
                        provider: None,
                        api: None,
                        context_budget: None,
                        max_tokens: None,
                        reasoning: atman_proto::composer::ComposerReasoning::ProviderDefault,
                        enabled: true,
                    };
                    std::iter::once(item(
                        "New model".into(),
                        String::new(),
                        edit(None, String::new(), default),
                    ))
                    .chain(catalog.rows.iter().map(|row| {
                        let action = row.options.as_ref().map_or(Action::None, |options| {
                            edit(Some(row.name.clone()), row.model.clone(), options.clone())
                        });
                        item(row.name.clone(), row.model.clone(), action)
                    }))
                    .collect()
                }
                HostSettingsPage::Aliases { catalog } => {
                    let edit = |original, model| {
                        Action::EditHostDefinition(Box::new(HostDefinitionSelection {
                            host: host.clone(),
                            request: request.clone(),
                            scope: catalog.scope.clone(),
                            revision: catalog.revision.clone(),
                            original,
                            model,
                            options: None,
                        }))
                    };
                    std::iter::once(item(
                        "New alias".into(),
                        String::new(),
                        edit(None, String::new()),
                    ))
                    .chain(catalog.rows.iter().map(|row| {
                        item(
                            row.name.clone(),
                            row.model.clone(),
                            edit(Some(row.name.clone()), row.model.clone()),
                        )
                    }))
                    .collect()
                }
                HostSettingsPage::Mcp { catalog } => {
                    let edit = |row| {
                        Action::EditHostMcp(Box::new(HostMcpSelection {
                            host: host.clone(),
                            read: request.clone(),
                            scope: catalog.scope.clone(),
                            row,
                        }))
                    };
                    std::iter::once(item("New MCP server".into(), String::new(), edit(None)))
                        .chain(catalog.rows.iter().map(|row| {
                            item(
                                row.name.clone(),
                                format!(
                                    "{} · {}",
                                    row.destination,
                                    if row.disabled { "Disabled" } else { "Enabled" }
                                ),
                                edit(Some(row.clone())),
                            )
                        }))
                        .collect()
                }
                HostSettingsPage::Media { catalog } => catalog
                    .sections
                    .iter()
                    .map(|section| {
                        let value = |key: &str| {
                            section.values.get(key).and_then(|value| match value {
                                atman_proto::media_settings::MediaValue::Text(text) => {
                                    Some(text.as_str())
                                }
                                _ => None,
                            })
                        };
                        let detail = if section.configured {
                            [value("model"), value("provider").or(value("base_url"))]
                                .into_iter()
                                .flatten()
                                .collect::<Vec<_>>()
                                .join(" · ")
                        } else {
                            "Not set up".to_owned()
                        };
                        item(
                            media::title(section.kind).into(),
                            detail,
                            Action::EditHostMedia(Box::new(HostMediaSelection {
                                host: host.clone(),
                                read: request.clone(),
                                scope: catalog.scope.clone(),
                                revision: catalog.revision.clone(),
                                section: section.clone(),
                                providers: catalog.providers.clone(),
                                example: catalog.video_example.clone(),
                            })),
                        )
                    })
                    // After the sections, so the first row stays the first thing to open.
                    .chain(
                        catalog
                            .problems
                            .iter()
                            .enumerate()
                            // The title is also the row key, so each notice needs its own.
                            .map(|(at, problem)| {
                                let title = match at {
                                    0 => "Notice".to_owned(),
                                    n => format!("Notice {}", n + 1),
                                };
                                item(title, problem.clone(), Action::None)
                            }),
                    )
                    .collect(),
            },
        }
    }
}

fn counts(page: &HostSettingsPage) -> (usize, usize) {
    match page {
        HostSettingsPage::Providers { catalog } => (catalog.rows.len(), catalog.total),
        HostSettingsPage::Models { catalog } | HostSettingsPage::Aliases { catalog } => {
            (catalog.rows.len(), catalog.total)
        }
        HostSettingsPage::Mcp { catalog } => (catalog.rows.len(), catalog.total),
        HostSettingsPage::Media { catalog } => (catalog.sections.len(), catalog.sections.len()),
    }
}
