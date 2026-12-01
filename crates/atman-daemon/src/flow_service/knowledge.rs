use super::*;
use atman_proto::knowledge::{
    FlowKnowledgePage, FlowKnowledgeRequest, KnowledgeEntry, KnowledgeSection,
};
use atman_runtime::{
    Value as AtValue, ValueJson,
    memory::ConfessionStore,
    tool::{ToolArgs, ToolCtx},
};

pub(super) async fn read(
    state: &Arc<DaemonState>,
    request: FlowKnowledgeRequest,
) -> anyhow::Result<Value> {
    let service = state
        .session_service
        .get()
        .context("Session is not attached")?;
    let flow = core_address(request.flow.clone());
    let session = service.host.session(flow.session_id.0)?;
    let worker = service.host.flow(&flow).await?;
    anyhow::ensure!(
        !worker.is_transient() && !worker.is_stopped(),
        "Knowledge source is unavailable"
    );
    let project = worker.project().await?;
    let query = request.query.trim().to_lowercase();
    let mut content = None;
    let mut rows = Vec::new();
    let mut total = 0;
    let mut visit = |id: &str, title: &str, scope: &str| {
        if ![id, title, scope]
            .iter()
            .any(|value| value.to_lowercase().contains(&query))
        {
            return false;
        }
        if total >= request.offset && rows.len() < 48 {
            rows.push(KnowledgeEntry {
                id: id.into(),
                title: super::history_search::bounded(title.into(), 1024),
                scope: super::history_search::bounded(scope.into(), 256),
            });
        }
        total += 1;
        request.selected.as_deref() == Some(id)
    };
    match request.section {
        KnowledgeSection::Confessions => {
            if let Some(project) = &project {
                let store = ConfessionStore::at(project.storage_root().join("confessions"));
                for view in store.list_with_meta(false).await? {
                    let c = view.confession;
                    if visit(
                        &c.id.to_string(),
                        &c.trigger,
                        view.category.as_deref().unwrap_or("Project"),
                    ) {
                        content = Some(format!(
                            "{}\n\nRule\n{}\n\nAction\n{}\n\nReason\n{}\n\nMitigation\n{}",
                            c.trigger, c.rule_violated, c.what_i_did, c.why, c.mitigation
                        ));
                    }
                }
            }
        }
        KnowledgeSection::Rules => {
            let snapshot = session.snapshot().await?;
            let executor = service
                .executor(
                    state,
                    &snapshot.catalog.descriptor,
                    project.as_ref(),
                    execution::launcher_home(state),
                )
                .await?;
            if let Some(tool) = executor.tools.get("rule.fetch") {
                let ctx = ToolCtx::new();
                let AtValue::List(index) = tool
                    .call(
                        ToolArgs {
                            positional: vec![],
                            named: vec![],
                        },
                        &ctx,
                    )
                    .await?
                else {
                    anyhow::bail!("Active rule index is unavailable");
                };
                // rule.fetch(name) resolves the first entry of that name.
                let mut names = std::collections::HashSet::new();
                for rule in index {
                    let fields = rule.to_json()?;
                    let Some(name) = fields["name"].as_str() else {
                        continue;
                    };
                    if !names.insert(name.to_owned()) {
                        continue;
                    }
                    let description = fields["description"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .unwrap_or(name);
                    if visit(name, description, fields["scope"].as_str().unwrap_or("")) {
                        if let AtValue::Str(text) = tool
                            .call(
                                ToolArgs {
                                    positional: vec![],
                                    named: vec![("name".into(), AtValue::Str(name.into()))],
                                },
                                &ctx,
                            )
                            .await?
                        {
                            content = Some(text);
                        }
                    }
                }
            }
        }
    }
    Ok(serde_json::to_value(FlowKnowledgePage {
        flow: request.flow,
        section: request.section,
        query: request.query,
        offset: request.offset,
        selected: request.selected,
        content: content.map(|text| super::history_search::bounded(text, 128 * 1024)),
        total,
        rows,
    })?)
}
