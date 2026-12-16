//! Host-owned flow event observation, independent of recipient execution.

use std::{collections::HashMap, io, num::NonZeroUsize, sync::Arc};

use futures::{FutureExt, future::BoxFuture};
use tokio::sync::watch;
use tokio_util::task::AbortOnDropHandle;

use super::{
    FlowWorker,
    host::{RuntimeHost, WeakRuntimeHost},
};
use crate::flow_store::access::FlowAction;
use crate::flow_store::{
    FlowRef, FlowStore,
    inbox::DeliveryMode,
    invalid,
    subscription::{
        FlowEventFilter, FlowSubscription, ObservationAnchor, SubscriptionPurpose,
        SubscriptionRecord, SubscriptionStatus,
    },
    watch_edit::WatchDefinition,
};

#[derive(Clone, Copy, Debug)]
pub(super) enum WatchFilterSpec {
    Exact,
    /// Auto-reply watcher for an interjection: resolves the filter against the source's
    /// `ObservationAnchor` so an in-flight turn that cannot consume `delivery` is excluded,
    /// while remaining idempotent on retries even after that turn finishes.
    InterjectReply(DeliveryMode),
}

/// A retained subscription that could not advance. Retrying never resets its durable cursor.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ObservationIssue {
    pub source: FlowRef,
    pub reason: String,
}

impl FlowWorker {
    /// Cancel a user subscription without requiring an executing turn. The host authenticates the caller and authorizes this owner inside the serialized storage operation; accepted notifications remain in the inbox.
    pub async fn unwatch(
        &self,
        id: uuid::Uuid,
        authorize: impl FnOnce(&FlowRef) -> io::Result<()> + Send + 'static,
    ) -> io::Result<crate::flow_store::position::FlowPosition> {
        let resources = self.resources.clone();
        self.request(move |store| {
            authorize(store.state().address())?;
            let flow = store
                .flow_subscriptions()
                .find(|record| record.subscription.id == id);
            let receipt = match flow {
                Some(record)
                    if record.subscription.purpose
                        == crate::flow_store::subscription::SubscriptionPurpose::Watcher =>
                {
                    store.unsubscribe_events(id)?
                }
                Some(_) => {
                    return Err(crate::flow_store::invalid(
                        "internal result routes are not watcher controls",
                    ));
                }
                None => store.unregister_process_watch(id)?,
            };
            resources.observers.refresh();
            Ok(receipt)
        })
        .await
    }

    pub async fn flow_subscriptions(&self) -> io::Result<Vec<SubscriptionRecord>> {
        self.request(|store| Ok(store.flow_subscriptions().cloned().collect()))
            .await
    }

    pub fn subscribe_observation_issues(&self) -> watch::Receiver<Vec<ObservationIssue>> {
        self.observation_issues.subscribe()
    }

    /// Request another scan after an external storage failure has been resolved.
    pub fn retry_observations(&self) {
        self.observation_retry.send_modify(|_| {});
    }
}

impl RuntimeHost {
    /// Register durable observation without claiming a turn. Owner authorization is rechecked at each storage boundary; new registrations also require current watch grants. Identical retries retain their original source cursor, including after cancellation or source access loss.
    pub async fn watch_events(
        &self,
        owner: FlowRef,
        subscription: FlowSubscription,
        authorize_owner: impl Fn(&FlowRef) -> io::Result<()> + Send + Sync + 'static,
    ) -> io::Result<SubscriptionRecord> {
        self.watch_events_with_spec(owner, subscription, WatchFilterSpec::Exact, authorize_owner)
            .await
    }

    pub(super) async fn watch_interject_reply(
        &self,
        owner: FlowRef,
        id: uuid::Uuid,
        source: FlowRef,
        delivery: DeliveryMode,
        authorize_owner: impl Fn(&FlowRef) -> io::Result<()> + Send + Sync + 'static,
    ) -> io::Result<SubscriptionRecord> {
        let base = FlowSubscription {
            id,
            source,
            filter: FlowEventFilter::FinalAnswers,
            once: true,
            expires_at: None,
            purpose: SubscriptionPurpose::Watcher,
            reply: None,
        };
        self.watch_events_with_spec(
            owner,
            base,
            WatchFilterSpec::InterjectReply(delivery),
            authorize_owner,
        )
        .await
    }

    async fn watch_events_with_spec(
        &self,
        owner: FlowRef,
        mut subscription: FlowSubscription,
        spec: WatchFilterSpec,
        authorize_owner: impl Fn(&FlowRef) -> io::Result<()> + Send + Sync + 'static,
    ) -> io::Result<SubscriptionRecord> {
        if self.peer_port().is_some() {
            return super::peer::watch_native_with_spec(
                self,
                owner,
                subscription,
                spec,
                Arc::new(authorize_owner),
            )
            .await;
        }
        authorize_owner(&owner)?;
        let authorize_owner = Arc::new(authorize_owner);
        let recipient = self.flow(&owner).await?;
        let authorize = authorize_owner.clone();
        let requested = subscription.clone();
        if let Some(record) = recipient
            .request(move |store| {
                authorize(store.state().address())?;
                existing_subscription_for_spec(store, &requested, spec)
            })
            .await?
        {
            return Ok(record);
        }
        let anchor = self
            .watch_anchor(&owner, &subscription.source, authorize_owner.clone())
            .await?;
        if let WatchFilterSpec::InterjectReply(delivery) = spec {
            subscription.filter = anchor.reply_filter(delivery);
        }
        let host = self.clone();
        recipient
            .request(move |store| {
                authorize_owner(store.state().address())?;
                // An identical concurrent request may already have committed an earlier anchor.
                if let Some(record) = existing_subscription_for_spec(store, &subscription, spec)? {
                    return Ok(record);
                }
                host.authorize_observation(store.state().address(), &subscription.source)?;
                store.subscribe_events(subscription.clone(), &anchor)?;
                existing_subscription_for_spec(store, &subscription, spec)?
                    .ok_or_else(|| invalid("subscription was not committed"))
            })
            .await
    }

    /// Atomically replace an owned user subscription without claiming a turn. Identical retries return their original receipt; new edits recheck owner authority and source access at the commit boundary.
    pub async fn replace_watcher(
        &self,
        owner: FlowRef,
        expected: WatchDefinition,
        replacement: WatchDefinition,
        authorize_owner: impl Fn(&FlowRef) -> io::Result<()> + Send + Sync + 'static,
    ) -> io::Result<crate::flow_store::position::FlowPosition> {
        if self.peer_port().is_some()
            && let WatchDefinition::Flow(subscription) = &replacement
        {
            return super::peer::replace_native(
                self,
                owner,
                expected,
                subscription.clone(),
                Arc::new(authorize_owner),
            )
            .await;
        }
        authorize_owner(&owner)?;
        let authorize_owner = Arc::new(authorize_owner);
        let recipient = self.flow(&owner).await?;
        let authorize = authorize_owner.clone();
        let old = expected.clone();
        let new = replacement.clone();
        if let Some(receipt) = recipient
            .request(move |store| {
                authorize(store.state().address())?;
                store.watcher_replacement(&old, &new)
            })
            .await?
        {
            return Ok(receipt);
        }
        let subscription = match replacement {
            WatchDefinition::Process(watch) => {
                return recipient
                    .replace_process_source(expected, watch, move |address| {
                        authorize_owner(address)
                    })
                    .await;
            }
            WatchDefinition::Flow(subscription) => subscription,
        };
        let anchor = self
            .watch_anchor(&owner, &subscription.source, authorize_owner.clone())
            .await?;
        let host = self.clone();
        let resources = recipient.resources.clone();
        recipient
            .request(move |store| {
                authorize_owner(store.state().address())?;
                if let Some(receipt) = store
                    .watcher_replacement(&expected, &WatchDefinition::Flow(subscription.clone()))?
                {
                    return Ok(receipt);
                }
                host.authorize_observation(store.state().address(), &subscription.source)?;
                let receipt = store.replace_flow_watch(expected, subscription, &anchor)?;
                // Retire process matchers even when the caller drops its acknowledgement.
                resources.observers.refresh();
                Ok(receipt)
            })
            .await
    }

    async fn watch_anchor(
        &self,
        owner: &FlowRef,
        source: &FlowRef,
        authorize: Arc<impl Fn(&FlowRef) -> io::Result<()> + Send + Sync + 'static>,
    ) -> io::Result<ObservationAnchor> {
        self.authorize_observation(owner, source)?;
        let host = self.clone();
        let recipient_address = owner.clone();
        self.flow(source)
            .await?
            .request(move |store| {
                authorize(&recipient_address)?;
                host.authorize_observation(&recipient_address, store.state().address())?;
                Ok(store.observation_anchor())
            })
            .await
    }

    pub(super) fn authorize_observation(
        &self,
        recipient: &FlowRef,
        source: &FlowRef,
    ) -> io::Result<()> {
        let session = self.session(recipient.session_id.0)?;
        if !self.allows_access(&session, recipient, source, FlowAction::Watch)
            && !session
                .access
                .read()
                .unwrap()
                .allows_pending_watch_source(recipient, source)
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "flow observation is outside the current access grants",
            ));
        }
        Ok(())
    }
}

pub(super) fn existing_subscription_for_spec(
    store: &FlowStore,
    requested: &FlowSubscription,
    spec: WatchFilterSpec,
) -> io::Result<Option<SubscriptionRecord>> {
    let existing = store
        .flow_subscriptions()
        .find(|record| record.subscription.id == requested.id);
    match existing {
        Some(record) => {
            let compatible = match spec {
                WatchFilterSpec::Exact => record.subscription == *requested,
                WatchFilterSpec::InterjectReply(_) => {
                    record.subscription.id == requested.id
                        && record.subscription.source == requested.source
                        && record.subscription.once == requested.once
                        && record.subscription.purpose == requested.purpose
                        && record.subscription.expires_at == requested.expires_at
                        && record.subscription.reply == requested.reply
                        && matches!(
                            record.subscription.filter,
                            FlowEventFilter::FinalAnswers | FlowEventFilter::AnswersExceptTurn(_)
                        )
                }
            };
            if !compatible {
                return Err(invalid(
                    "subscription identity conflicts with recorded registration",
                ));
            }
            Ok(Some(record.clone()))
        }
        None => Ok(None),
    }
}

pub(super) fn start(recipient: FlowWorker, host: WeakRuntimeHost) -> AbortOnDropHandle<()> {
    AbortOnDropHandle::new(tokio::spawn(async move {
        tokio::join!(
            observe(recipient.clone(), host.clone()),
            super::send::reconcile(recipient, host),
        );
    }))
}

async fn observe(recipient: FlowWorker, host: WeakRuntimeHost) {
    let Ok(directory) = host.upgrade() else {
        return;
    };
    let mut directory_changes = directory.changes();
    drop(directory);
    let mut recipient_changes = recipient.subscribe_commits();
    let mut retries = recipient.observation_retry.subscribe();
    loop {
        if recipient.is_stopped() {
            return;
        }
        directory_changes.borrow_and_update();
        recipient_changes.borrow_and_update();
        retries.borrow_and_update();
        let snapshot = recipient
            .request(|store| {
                if !store.state().accepts_input() {
                    return Ok(
                        matches!(store.state().state(), atman_rt::InstanceState::Prepared)
                            .then(|| (Vec::new(), None)),
                    );
                }
                let now = chrono::Utc::now();
                store.expire_flow_watches(now)?;
                store.fire_due_timers(now)?;
                Ok(Some((
                    store.flow_subscriptions().cloned().collect::<Vec<_>>(),
                    store.next_timer_deadline(),
                )))
            })
            .await;
        let records = match snapshot {
            Ok(records) => records,
            Err(error) => {
                let issue = ObservationIssue {
                    source: recipient.address().clone(),
                    reason: error.to_string(),
                };
                recipient.observation_issues.send_if_modified(|issues| {
                    if issues.as_slice() == std::slice::from_ref(&issue) {
                        return false;
                    }
                    *issues = vec![issue];
                    true
                });
                // A failed durable write must not spin on an already due deadline or silently
                // retire the observer. Retry only after an owner change or explicit request.
                tokio::select! {
                    result = directory_changes.changed() => { if result.is_err() { return; } }
                    result = recipient_changes.changed() => { if result.is_err() { return; } }
                    result = retries.changed() => { if result.is_err() { return; } }
                }
                continue;
            }
        };
        let Some((records, timer_deadline)) = records else {
            recipient.observation_issues.send_if_modified(|issues| {
                let changed = !issues.is_empty();
                issues.clear();
                changed
            });
            return;
        };
        let deadline = records
            .iter()
            .filter(|record| record.status == SubscriptionStatus::Active)
            .filter_map(|record| record.subscription.expires_at)
            .chain(timer_deadline)
            .min();
        let mut positions: HashMap<FlowRef, u64> = HashMap::new();
        for record in records
            .into_iter()
            .filter(|r| r.status == SubscriptionStatus::Active)
        {
            positions
                .entry(record.subscription.source)
                .and_modify(|p| *p = (*p).min(record.cursor))
                .or_insert(record.cursor);
        }
        let mut positions: Vec<_> = positions.into_iter().collect();
        positions.sort_by_key(|(source, _)| (source.session_id.0, source.instance_id.0.0));
        let mut waits: Vec<BoxFuture<'_, ()>> = Vec::new();
        let mut issues = Vec::new();
        let (scope, mut changes) = recipient.scope_observation().await;
        match recipient.observe_message_scopes(&mut changes).await {
            Ok(input_issues) => issues.extend(input_issues),
            Err(error) => issues.push(ObservationIssue {
                source: recipient.address().clone(),
                reason: error.to_string(),
            }),
        }
        for mut changes in changes {
            waits.push(
                async move {
                    let _ = changes.changed().await;
                }
                .boxed(),
            );
        }
        match scope {
            Ok(admission) => {
                if let Err(error) = recipient.observe_task_scope(admission).await {
                    issues.push(ObservationIssue {
                        source: recipient.address().clone(),
                        reason: error.to_string(),
                    });
                }
            }
            Err(error) => issues.push(ObservationIssue {
                source: recipient.address().clone(),
                reason: error.to_string(),
            }),
        }
        let mut remote_sources = false;
        for (source, after) in positions {
            if let Ok(directory) = host.upgrade() {
                remote_sources |= directory.peer_port().is_some()
                    && directory.session(source.session_id.0).is_err();
            }
            let result = scan(&host, &recipient, source.clone(), after, &mut waits).await;
            if let Err(error) = result {
                issues.push(ObservationIssue {
                    source,
                    reason: error.to_string(),
                });
            }
        }
        recipient.observation_issues.send_if_modified(|previous| {
            if *previous == issues {
                return false;
            }
            *previous = issues;
            true
        });
        // All receivers are established before their corresponding reads. An arriving source fact,
        // registration, or grant change remains pending while the scan is in progress.
        let has_sources = !waits.is_empty();
        tokio::select! {
            result = directory_changes.changed() => { if result.is_err() { return; } }
            result = recipient_changes.changed() => { if result.is_err() { return; } }
            result = retries.changed() => { if result.is_err() { return; } }
            _ = async { match deadline { Some(at) => tokio::time::sleep((at - chrono::Utc::now()).to_std().unwrap_or_default()).await, None => std::future::pending().await } } => {}
            _ = async { futures::future::select_all(waits).await }, if has_sources => {}
            _ = tokio::time::sleep(std::time::Duration::from_millis(250)), if remote_sources => {}
        }
        // Continuously ready sources must not monopolize the executor.
        tokio::task::yield_now().await;
    }
}

async fn scan(
    host: &WeakRuntimeHost,
    recipient: &FlowWorker,
    source: FlowRef,
    after: u64,
    waits: &mut Vec<BoxFuture<'static, ()>>,
) -> io::Result<()> {
    let directory = host.upgrade()?;
    if directory.peer_port().is_some() {
        if directory.session(source.session_id.0).is_ok() {
            let publisher = directory.flow(&source).await?;
            let mut changes = publisher.subscribe_commits();
            changes.borrow_and_update();
            waits.push(
                async move {
                    let _ = changes.changed().await;
                }
                .boxed(),
            );
        }
        if super::peer::scan_subscription(&directory, recipient, &source, after)
            .await?
            .is_some()
        {
            return Ok(());
        }
    }
    directory.authorize_observation(recipient.address(), &source)?;
    let publisher = directory.flow(&source).await?;
    drop(directory);
    let mut changes = publisher.subscribe_commits();
    changes.borrow_and_update();
    // Retain only a notification receiver while idle, never a strong host reference.
    waits.push(
        async move {
            let _ = changes.changed().await;
        }
        .boxed(),
    );
    let owner = host.clone();
    let target = recipient.address().clone();
    let page = publisher
        .request(move |store| {
            owner
                .upgrade()?
                .authorize_observation(&target, store.state().address())?;
            store.events_after(after, NonZeroUsize::new(64).unwrap())
        })
        .await?;
    if page.through() == after {
        return Ok(());
    }
    let owner = host.clone();
    let watched_source = source.clone();
    let still_active = recipient
        .request(move |store| {
            owner
                .upgrade()?
                .authorize_observation(store.state().address(), &watched_source)?;
            store.observe_events(&page)?;
            Ok(store.flow_subscriptions().any(|record| {
                record.subscription.source == watched_source
                    && record.status == SubscriptionStatus::Active
            }))
        })
        .await?;
    if !still_active
        && let Ok(directory) = host.upgrade()
        && let Ok(session) = directory.session(recipient.address().session_id.0)
    {
        session
            .access
            .write()
            .unwrap()
            .clear_pending_watches_for_source(recipient.address(), &source);
    }
    Ok(())
}
