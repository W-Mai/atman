pub(super) mod organization;
use super::*;
use atman_proto::knowledge::*;
use atman_runtime::{
    Value as AtValue, ValueJson,
    memory::{
        ConfessionStore, MemoryId,
        confession::{ConfessionChange, ConfessionFields},
    },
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
    let mut confession = None;
    let mut history = None;
    let mut rule_source = None;
    let mut rows = Vec::new();
    let mut total = 0;
    let mut visit = |id: &str, title: &str, scope: &str, extra: &[&str]| {
        if !query.is_empty()
            && ![id, title, scope]
                .iter()
                .chain(extra)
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
                let records = store.list_with_meta(false).await?;
                for view in &records {
                    let c = &view.confession;
                    // Only a date-like query needs a formatted date for every record.
                    let date = query
                        .as_bytes()
                        .first()
                        .is_some_and(u8::is_ascii_digit)
                        .then(|| c.created_at.format("%Y-%m-%d").to_string());
                    if visit(
                        &c.id.to_string(),
                        &c.trigger,
                        view.category.as_deref().unwrap_or("Project"),
                        &[
                            &c.rule_violated,
                            &c.mitigation,
                            date.as_deref().unwrap_or(""),
                        ],
                    ) {
                        if let Some(offset) = request.history_offset {
                            // A later revision can arrive between the two reads. Only show the observed revision's prefix.
                            let changes = store.history(&c.id).await?;
                            let total = changes.len().min(view.revision as usize);
                            history = Some(KnowledgeHistory {
                                offset,
                                total,
                                entries: changes
                                    .into_iter()
                                    .take(total)
                                    .skip(offset)
                                    .take(8)
                                    .map(history_entry)
                                    .collect(),
                            });
                        }
                        content = Some(format!(
                            "{}\n\nRule\n{}\n\nAction\n{}\n\nReason\n{}\n\nMitigation\n{}",
                            c.trigger, c.rule_violated, c.what_i_did, c.why, c.mitigation
                        ));
                        let fields = KnowledgeFields {
                            trigger: c.trigger.clone(),
                            rule_violated: c.rule_violated.clone(),
                            what_i_did: c.what_i_did.clone(),
                            why: c.why.clone(),
                            mitigation: c.mitigation.clone(),
                        };
                        confession = Some(KnowledgeConfession {
                            category: view
                                .category
                                .as_ref()
                                .map(|s| super::history_search::bounded(s.clone(), 256)),
                            related: relations(
                                &records,
                                &view.related_ids,
                                request.related_offset.unwrap_or(0),
                            ),
                            id: c.id.0,
                            revision: view.revision,
                            created_at: c.created_at,
                            fields: fields_fit(&fields).then_some(fields),
                        });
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
                    if visit(
                        name,
                        description,
                        fields["scope"].as_str().unwrap_or(""),
                        &[fields["source_path"].as_str().unwrap_or("")],
                    ) {
                        let field = |name: &str| {
                            super::history_search::bounded(
                                fields[name].as_str().unwrap_or("").to_owned(),
                                4096,
                            )
                        };
                        rule_source = Some(KnowledgeRuleSource {
                            scope: field("scope"),
                            source: field("source"),
                            path: field("source_path"),
                        });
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
        store: project
            .as_ref()
            .and_then(|p| p.storage_root().to_str())
            .map(str::to_owned),
        confession,
        rule_source,
        history,
        query: request.query,
        offset: request.offset,
        selected: request.selected,
        content: content.map(|text| super::history_search::bounded(text, 128 * 1024)),
        total,
        rows,
    })?)
}

fn relations(
    records: &[atman_runtime::memory::confession::ConfessionView],
    ids: &[MemoryId],
    offset: usize,
) -> Option<KnowledgeRelations> {
    if ids.is_empty() {
        return None;
    }
    let keys = ids.iter().skip(offset).take(24).collect::<Vec<_>>();
    let mut titles = keys
        .iter()
        .map(|id| (*id, None))
        .collect::<std::collections::HashMap<_, _>>();
    for record in records {
        if let Some(title) = titles.get_mut(&record.confession.id) {
            *title = Some(super::history_search::bounded(
                record.confession.trigger.clone(),
                1024,
            ));
        }
    }
    let rows = keys
        .into_iter()
        .map(|id| KnowledgeRelation {
            id: id.0,
            title: titles[id].clone(),
        })
        .collect();
    Some(KnowledgeRelations {
        offset,
        total: ids.len(),
        rows,
    })
}

fn history_entry(change: ConfessionChange) -> String {
    let text = match change {
        ConfessionChange::Revised {
            changed_at,
            fields: f,
            ..
        } => format!(
            "{changed_at} · Revised\nTrigger: {}\nRule: {}\nAction: {}\nReason: {}\nMitigation: {}",
            f.trigger, f.rule_violated, f.what_i_did, f.why, f.mitigation
        ),
        ConfessionChange::Archived {
            changed_at, reason, ..
        } => format!("{changed_at} · Archived\n{reason}"),
        ConfessionChange::Organized {
            changed_at,
            category,
            related_ids,
            ..
        } => format!(
            "{changed_at} · Organized as {category} · {} related",
            related_ids.len()
        ),
    };
    super::history_search::bounded(text, 8192)
}

fn fields_fit(f: &KnowledgeFields) -> bool {
    [
        &f.trigger,
        &f.rule_violated,
        &f.what_i_did,
        &f.why,
        &f.mitigation,
    ]
    .iter()
    .map(|value| value.len())
    .sum::<usize>()
        <= 64 * 1024
}

pub(super) fn valid_change(change: &KnowledgeChange) -> bool {
    match change {
        KnowledgeChange::Revise { id, fields, .. } => !id.is_nil() && fields_fit(fields),
        KnowledgeChange::Archive { id, .. } => !id.is_nil(),
        KnowledgeChange::ReloadRules => true,
    }
}

pub(super) async fn edit(
    state: &Arc<DaemonState>,
    service: &SessionService,
    request: EditKnowledgeRequest,
) -> Result<Value> {
    let worker = service
        .host
        .flow(&core_address(request.flow.clone()))
        .await?;
    anyhow::ensure!(
        !worker.is_transient() && !worker.is_stopped(),
        "Knowledge source is unavailable"
    );
    let project = worker.project().await?.context("Project is unavailable")?;
    anyhow::ensure!(
        project.storage_root().to_str() == Some(request.store.as_str()),
        "Project changed. Reopen Knowledge."
    );
    let session = service
        .session(request.flow.session_id.0)?
        .snapshot()
        .await?;
    let descriptor = &session.catalog.descriptor;
    let home = execution::launcher_home(state);
    let executor = service
        .executor(state, descriptor, Some(&project), home.clone())
        .await?;
    let store = || -> Result<ConfessionStore> {
        Ok(crate::bootstrap::project_confessions(
            &project,
            &executor,
            &execution::config(descriptor)?,
        ))
    };
    let changed = match request.change {
        KnowledgeChange::ReloadRules => {
            let rules = atman_runtime::atman_runtime::build_rule_fetch(
                Some(project.root()),
                home.as_deref(),
            )
            .await;
            executor.tools.register(Arc::new(rules));
            None
        }
        KnowledgeChange::Revise {
            id,
            revision,
            fields: f,
        } => Some(
            store()?
                .revise(
                    MemoryId(id),
                    revision,
                    ConfessionFields {
                        trigger: f.trigger,
                        rule_violated: f.rule_violated,
                        what_i_did: f.what_i_did,
                        why: f.why,
                        mitigation: f.mitigation,
                    },
                )
                .await?,
        ),
        KnowledgeChange::Archive { id, revision } => Some(
            store()?
                .archive(MemoryId(id), revision, "Archived by user".into())
                .await?,
        ),
    };
    let (id, revision) = changed.map(|v| (v.confession.id.0, v.revision)).unzip();
    Ok(serde_json::to_value(KnowledgeReceipt {
        flow: request.flow,
        store: request.store,
        id,
        revision,
    })?)
}
