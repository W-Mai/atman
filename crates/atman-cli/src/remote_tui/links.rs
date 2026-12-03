//! Read original relation records through the configured Host.

use anyhow::{Context, Result};
use atman_proto::{
    directories::{FlowLink, LinkKind, LinkTarget, ReadLinks},
    flows::FlowAddress,
};
use atman_runtime::flow_store::{
    FlowRef,
    access::AccessTarget,
    relation::{FlowRelation, RelationKind},
};
use atman_tui::flow_hub::{FlowHubPage, RelationProgress, RelationRange, RemoteLinksSource};

use super::{HostCatalog, connect};

pub(crate) async fn read(
    source: RemoteLinksSource,
    focus: Option<FlowRef>,
    range: RelationRange,
) -> Result<Box<FlowHubPage>> {
    let (client, _, _) = connect(
        &HostCatalog::load()?,
        &source.host.alias,
        Some(source.host.profile),
    )
    .await?;
    let (global, before) = match range {
        RelationRange::Session => (false, None),
        RelationRange::Catalog { before } => (true, before),
    };
    let page = client
        .links(ReadLinks {
            flow: source.flow.clone(),
            global,
            before,
        })
        .await?;
    let progress = if global {
        let errors = page
            .failures
            .into_iter()
            .map(|error| {
                let (session, reason) = error
                    .split_once(": ")
                    .context("Host returned an invalid link directory error")?;
                Ok((session.parse()?, reason.to_owned()))
            })
            .collect::<Result<_>>()?;
        Some(RelationProgress {
            scanned: page.inspected,
            total: page.total_sessions,
            next: page.next,
            errors,
        })
    } else {
        None
    };
    let scope = if global {
        "Host links"
    } else {
        "Session links"
    };
    let title = format!("{} / {scope}", source.host.alias);
    Ok(Box::new(FlowHubPage::Relations {
        session: source.flow.session_id.0,
        remote: Some(source),
        title,
        focus,
        relations: page.links.into_iter().map(project).collect(),
        range,
        progress,
    }))
}

fn core(flow: FlowAddress) -> FlowRef {
    FlowRef {
        session_id: flow.session_id.0.into(),
        instance_id: atman_rt::FlowInstanceId(flow.instance_id.into()),
    }
}

fn project(link: FlowLink) -> FlowRelation {
    FlowRelation {
        source: core(link.source),
        target: match link.target {
            LinkTarget::Flow(flow) => AccessTarget::Flow(core(flow)),
            LinkTarget::Session(session) => AccessTarget::Session(session),
            LinkTarget::AllSessions => AccessTarget::AllSessions,
        },
        kind: match link.kind {
            LinkKind::Created => RelationKind::Created,
            LinkKind::Read => RelationKind::Read,
            LinkKind::Watch => RelationKind::Watch,
            LinkKind::Interject => RelationKind::Interject,
        },
        id: link.id,
        active: link.active,
    }
}
