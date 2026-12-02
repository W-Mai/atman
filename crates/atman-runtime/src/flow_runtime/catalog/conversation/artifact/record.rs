use super::*;

pub enum ConversationRecordResult<T> {
    Ready(T),
    Capacity(ConversationCapacity),
    SourceChanged,
    InvalidRange,
    Unavailable,
}

impl SessionCatalog {
    /// Reuse display text for the same source and item while the original journal stamp matches.
    pub async fn read_conversation_text<T: Send + 'static>(
        &self,
        selection: &SourceSelection,
        head: &HistoryHead,
        item: ConversationItemId,
        cache: Arc<ConversationArtifactSources>,
        authorize: impl Fn(&FlowRef) -> io::Result<()>,
        project: impl FnOnce(&crate::message::display_text::DisplayText) -> io::Result<T>
        + Send
        + 'static,
    ) -> io::Result<ConversationRecordResult<T>> {
        self.read_conversation_record(selection, head, cache, authorize, move |source| {
            source.project_message_text(item, project)
        })
        .await
    }

    pub async fn read_conversation_message<T: Send + 'static>(
        &self,
        selection: &SourceSelection,
        head: &HistoryHead,
        item: ConversationItemId,
        cache: Arc<ConversationArtifactSources>,
        authorize: impl Fn(&FlowRef) -> io::Result<()>,
        project: impl FnOnce(&crate::message::Message) -> io::Result<T> + Send + 'static,
    ) -> io::Result<ConversationRecordResult<T>> {
        self.read_conversation_record(selection, head, cache, authorize, move |source| {
            source.project_message(item, project)
        })
        .await
    }

    pub(super) async fn read_conversation_record<T: Send + 'static>(
        &self,
        selection: &SourceSelection,
        head: &HistoryHead,
        cache: Arc<ConversationArtifactSources>,
        authorize: impl Fn(&FlowRef) -> io::Result<()>,
        project: impl FnOnce(
            &mut PreparedConversationSource,
        ) -> io::Result<Result<T, ConversationCapacity>>
        + Send
        + 'static,
    ) -> io::Result<ConversationRecordResult<T>> {
        use ConversationRecordResult as Reply;

        let flow = selection.flow.clone();
        authorize(&flow)?;
        let Ok(permit) = READERS.try_acquire() else {
            return Ok(Reply::Capacity(ConversationCapacity {
                kind: ConversationCapacityKind::ReadersBusy,
                required_at_least: MAX_READERS + 1,
                allowed: MAX_READERS,
                restart_required: false,
            }));
        };
        let permit = Arc::new(permit);
        let root = self.recorded_root()?;
        let observation = Observation::default();
        let mut source = match self
            .prepare_record_source(
                &cache,
                &root,
                (selection, head),
                &permit,
                &observation,
                false,
            )
            .await
        {
            Ok(Ok(source)) => source,
            Ok(Err(capacity)) => return Ok(Reply::Capacity(capacity)),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                return Ok(Reply::SourceChanged);
            }
            Err(error) => return Err(error),
        };
        if let Err(error) = authorize(&flow) {
            crate::read_work::retire((source, Arc::clone(&permit)));
            return Err(error);
        }
        let result = read_step(&permit, move || {
            if !source.storage_is_current() {
                return Ok(Reply::SourceChanged);
            }
            let result = match project(&mut source) {
                Ok(Ok(page)) => Reply::Ready(page),
                Ok(Err(capacity)) => Reply::Capacity(capacity),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Reply::Unavailable,
                Err(error) if error.kind() == io::ErrorKind::InvalidInput => Reply::InvalidRange,
                Err(error) => return Err(error),
            };
            if !source.storage_is_current() {
                return Ok(Reply::SourceChanged);
            }
            cache.retain(root, source);
            Ok(result)
        })
        .await?;
        authorize(&flow)?;
        Ok(result)
    }
}
