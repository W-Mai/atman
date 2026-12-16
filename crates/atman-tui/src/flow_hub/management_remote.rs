//! Host-qualified views of a remote management Profile's acknowledged bindings.

use std::collections::BTreeSet;

use atman_proto::flows::{
    FlowAddress, ManagementAction, ManagementGrant, ManagementGrantView, ManagementProfileView,
    ManagementTarget, SelectManagementRequest,
};
use atman_runtime::flow_store::{
    FlowRef,
    access::{AccessTarget, FlowAction, FlowGrant},
};
use uuid::Uuid;

use super::{
    Action, HubRequest,
    page::{Row, RowKey},
};
use crate::control::RemoteHost;

#[derive(Clone, Debug)]
pub struct RemoteManagementChange {
    pub host: RemoteHost,
    pub request: SelectManagementRequest,
}

pub struct SelectedManagementPage {
    pub hidden: BTreeSet<String>,
    pub local: bool,
    pub hosts: Vec<(RemoteHost, ManagementProfileView)>,
    pub failures: Vec<(String, String)>,
}

impl SelectedManagementPage {
    pub(super) fn first(&self) -> HubRequest {
        HubRequest::SelectedManagement {
            hidden: self.hidden.clone(),
        }
    }

    pub(super) fn rows(&self) -> Vec<Row> {
        let local = self.local.then(|| Row {
            key: RowKey::ManagementField("Local"),
            title: "local".into(),
            detail: "Local management Profile".into(),
            action: Action::Load(HubRequest::Management { grant: None }),
        });
        local
            .into_iter()
            .chain(self.hosts.iter().map(|(host, profile)| Row {
                key: RowKey::RemoteManagementHost(host.clone()),
                title: host.alias.to_string(),
                detail: profile.unavailable.clone().unwrap_or_else(|| {
                    profile.profile.management.as_ref().map_or_else(
                        || "Management Session available to initialize".into(),
                        |binding| {
                            format!(
                                "{} · {} grants",
                                binding.session.title,
                                binding.grants.len()
                            )
                        },
                    )
                }),
                action: Action::Load(HubRequest::RemoteManagement {
                    host: host.clone(),
                    grant: None,
                }),
            }))
            .chain(self.failures.iter().map(|(alias, error)| Row {
                key: RowKey::SessionHostFailure(alias.clone()),
                title: format!("{alias} · unavailable"),
                detail: error.clone(),
                action: Action::Load(self.first()),
            }))
            .collect()
    }

    pub(super) fn total(&self) -> usize {
        usize::from(self.local) + self.hosts.len() + self.failures.len()
    }
}

pub struct RemoteManagementPage {
    pub host: RemoteHost,
    pub view: ManagementProfileView,
    pub grant: Option<Uuid>,
    pub title: String,
    revoke: Option<RemoteManagementChange>,
}

impl RemoteManagementPage {
    pub fn new(
        host: RemoteHost,
        view: ManagementProfileView,
        grant: Option<Uuid>,
    ) -> Result<Self, String> {
        if view.profile.profile_id != host.profile {
            return Err("Management observation belongs to another Profile".into());
        }
        if view.profile.management.as_ref().is_some_and(|binding| {
            binding.session.id.0.is_nil()
                || binding.grants.iter().any(|grant| {
                    grant.grantee.session_id != binding.session.id
                        || grant.grantee.instance_id.is_nil()
                })
        }) {
            return Err("Management grants have an invalid source Session".into());
        }
        let revoke = grant
            .map(|id| {
                let binding = view
                    .profile
                    .management
                    .as_ref()
                    .ok_or("Management is not configured")?;
                if !binding.grants.iter().any(|grant| grant.id == id) {
                    return Err("Grant is no longer present. Refresh Management.");
                }
                let grants = binding
                    .grants
                    .iter()
                    .filter(|grant| grant.id != id)
                    .map(|grant| ManagementGrant {
                        id: grant.id,
                        instance_id: grant.grantee.instance_id,
                        target: grant.target.clone(),
                        actions: grant.actions.iter().copied().collect(),
                    })
                    .collect();
                Ok(RemoteManagementChange {
                    host: host.clone(),
                    request: SelectManagementRequest {
                        request_id: Uuid::now_v7(),
                        expected: view.profile.cursor.clone(),
                        session_id: binding.session.id.clone(),
                        grants,
                    },
                })
            })
            .transpose()?;
        let title = format!("Management / {}", host.alias);
        Ok(Self {
            host,
            view,
            grant,
            title,
            revoke,
        })
    }

    pub(super) fn first(&self) -> HubRequest {
        HubRequest::RemoteManagement {
            host: self.host.clone(),
            grant: self.grant,
        }
    }

    pub(super) fn rows(&self) -> Vec<Row> {
        let mut rows = vec![field(
            "Profile",
            format!(
                "{} · revision {}",
                self.view.profile.profile_id, self.view.profile.cursor.sequence
            ),
        )];
        let available = self.view.unavailable.is_none();
        if let Some(error) = &self.view.unavailable {
            rows.push(field("Authority unavailable", error.clone()));
        }
        if let Some(id) = self.grant {
            let binding = self
                .view
                .profile
                .management
                .as_ref()
                .expect("reviewed Management binding");
            let grant = binding
                .grants
                .iter()
                .find(|grant| grant.id == id)
                .expect("reviewed grant");
            rows.extend([
                field("Grant", grant.id.to_string()),
                field(
                    "Source Flow",
                    format!(
                        "Flow {}\nSession {}",
                        grant.grantee.instance_id, grant.grantee.session_id.0
                    ),
                ),
                field("Target", target(&grant.target)),
                field(
                    "Permissions",
                    grant
                        .actions
                        .iter()
                        .map(action_label)
                        .collect::<Vec<_>>()
                        .join(" · "),
                ),
            ]);
            if available {
                rows.push(Row {
                    key: RowKey::ManagementField("Edit"),
                    title: "Edit grant".into(),
                    detail: "Change source, target or permissions".into(),
                    action: Action::EditManagement,
                });
                rows.push(Row {
                    key: RowKey::ManagementField("Revoke"),
                    title: "Revoke grant".into(),
                    detail: "Commit removal against the reviewed Profile revision".into(),
                    action: Action::UpdateRemoteManagement(Box::new(
                        self.revoke.as_ref().unwrap().clone(),
                    )),
                });
                rows.push(field(
                    "Revocation effect",
                    "Takes effect for subsequent authorization checks; active calls finish".into(),
                ));
            }
            return rows;
        }
        rows.push(Row {
            key: RowKey::ManagementField("Open"),
            title: "Open management".into(),
            detail: format!("{} · Management Session", self.host.alias),
            action: if available {
                Action::OpenRemoteManagement(self.host.clone())
            } else {
                Action::None
            },
        });
        if available {
            rows.push(Row {
                key: RowKey::ManagementField("Binding"),
                title: if self.view.profile.management.is_some() {
                    "Change session"
                } else {
                    "Select existing session"
                }
                .into(),
                detail: "Review the Profile binding and explicit permissions".into(),
                action: Action::EditManagementBinding,
            });
        }
        if let Some(binding) = &self.view.profile.management {
            rows.push(Row {
                key: RowKey::ManagementField("Session"),
                title: binding.session.title.clone(),
                detail: binding.session.id.0.to_string(),
                action: Action::Load(HubRequest::RemoteFlows {
                    host: self.host.clone(),
                    session: binding.session.id.0,
                    before: None,
                }),
            });
            if available {
                rows.push(Row {
                    key: RowKey::ManagementField("New"),
                    title: "New grant".into(),
                    detail: "Choose a source Flow, target and permissions".into(),
                    action: Action::EditManagement,
                });
            }
            rows.push(field(
                "Explicit grants",
                "Only listed grants authorize cross-Flow access on this Host".into(),
            ));
            rows.extend(binding.grants.iter().map(|grant| Row {
                key: RowKey::ManagementGrant(grant.id),
                title: format!("Flow {}", grant.grantee.instance_id),
                detail: format!(
                    "{} · {} · {}",
                    grant.id,
                    target(&grant.target),
                    grant
                        .actions
                        .iter()
                        .map(action_label)
                        .collect::<Vec<_>>()
                        .join(" · ")
                ),
                action: Action::Load(HubRequest::RemoteManagement {
                    host: self.host.clone(),
                    grant: Some(grant.id),
                }),
            }));
        }
        rows
    }
}

fn field(name: &'static str, detail: String) -> Row {
    Row {
        key: RowKey::ManagementField(name),
        title: name.into(),
        detail,
        action: Action::None,
    }
}

fn target(target: &ManagementTarget) -> String {
    match target {
        ManagementTarget::Flow(flow) => {
            format!("Session {} · Flow {}", flow.session_id.0, flow.instance_id)
        }
        ManagementTarget::Session(session) => format!("Session {} · all flows", session.0),
        ManagementTarget::AllSessions => "All sessions on this Host".into(),
    }
}

fn action_label(action: &atman_proto::flows::ManagementAction) -> &'static str {
    use atman_proto::flows::ManagementAction::*;
    match action {
        Discover => "Discover",
        ReadOutput => "Read output",
        ReadContext => "Read context",
        Send => "Send messages",
        Watch => "Watch",
        Control => "Control execution",
        Rename => "Rename",
        ManageGoal => "Manage goal",
        Delegate => "Delegate",
        ApprovePermission => "Review approvals",
    }
}

const ACTIONS: [(ManagementAction, FlowAction); 10] = [
    (ManagementAction::Discover, FlowAction::Discover),
    (ManagementAction::ReadOutput, FlowAction::ReadOutput),
    (ManagementAction::ReadContext, FlowAction::ReadContext),
    (ManagementAction::Send, FlowAction::Send),
    (ManagementAction::Watch, FlowAction::Watch),
    (ManagementAction::Control, FlowAction::Control),
    (ManagementAction::Rename, FlowAction::Rename),
    (ManagementAction::ManageGoal, FlowAction::ManageGoal),
    (ManagementAction::Delegate, FlowAction::Delegate),
    (
        ManagementAction::ApprovePermission,
        FlowAction::ApprovePermission,
    ),
];

pub(super) fn decode_grant(grant: &ManagementGrantView) -> FlowGrant {
    let flow = |value: &FlowAddress| FlowRef {
        session_id: value.session_id.0.into(),
        instance_id: atman_rt::FlowInstanceId(value.instance_id.into()),
    };
    FlowGrant {
        id: grant.id,
        grantee: flow(&grant.grantee),
        target: match &grant.target {
            ManagementTarget::Flow(value) => AccessTarget::Flow(flow(value)),
            ManagementTarget::Session(value) => AccessTarget::Session(value.0),
            ManagementTarget::AllSessions => AccessTarget::AllSessions,
        },
        actions: ACTIONS
            .into_iter()
            .filter_map(|(wire, action)| grant.actions.contains(&wire).then_some(action))
            .collect(),
    }
}

pub(super) fn encode_grant(grant: &FlowGrant) -> ManagementGrant {
    ManagementGrant {
        id: grant.id,
        instance_id: grant.grantee.instance_id.0.0,
        target: match &grant.target {
            AccessTarget::Flow(flow) => ManagementTarget::Flow(FlowAddress {
                session_id: atman_proto::SessionId(flow.session_id.0),
                instance_id: flow.instance_id.0.0,
            }),
            AccessTarget::Session(session) => {
                ManagementTarget::Session(atman_proto::SessionId(*session))
            }
            AccessTarget::AllSessions | AccessTarget::RemoteHost(_) => {
                ManagementTarget::AllSessions
            }
        },
        actions: ACTIONS
            .into_iter()
            .filter_map(|(wire, action)| grant.actions.contains(&action).then_some(wire))
            .collect(),
    }
}
