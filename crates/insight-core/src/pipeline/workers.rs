//! Worker pools for the pipeline's stages.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use tokio::sync::{mpsc, Mutex, RwLock};
use tokio_util::sync::CancellationToken;

use iroh_blobs::Hash;
use iroh_docs::NamespaceId;

use crate::extraction::{extract, FailureKind, MAX_ORIGINAL_BYTES};
use crate::search::{document_external_id, DocumentToIndex, IndexWorkerHandle};
use crate::storage::{ExtractionInput, ResultState, Storage};

use super::extract_queue::ExtractQueue;
use super::index_queue::IndexQueue;
use super::progress::ProgressTracker;
use super::recovery::RecoveryQueue;
use super::types::{IndexJob, Stage};

/// Shared receiver for multiple workers pulling from one unbounded channel.
pub struct SharedReceiver<T> {
    rx: Arc<Mutex<mpsc::UnboundedReceiver<T>>>,
}

impl<T> SharedReceiver<T> {
    /// Share one channel between all the workers that read it.
    pub fn new_unbounded(rx: mpsc::UnboundedReceiver<T>) -> Self {
        Self {
            rx: Arc::new(Mutex::new(rx)),
        }
    }

    /// Receive the next item.
    pub async fn recv(&self) -> Option<T> {
        self.rx.lock().await.recv().await
    }

    /// Take the next item without waiting.
    pub async fn try_recv(&self) -> Option<T> {
        self.rx.try_lock().ok()?.try_recv().ok()
    }
}

impl<T> Clone for SharedReceiver<T> {
    fn clone(&self) -> Self {
        Self {
            rx: self.rx.clone(),
        }
    }
}

/// Documents waiting for a blob's content to arrive.
///
/// A peer can deliver an entry before its content, so the worker that needs the
/// bytes records what it is waiting for and the watcher releases exactly those
/// documents when that content lands. Waiting is grouped by the hash needed, so
/// one content-ready event never costs a scan of the collection.
/// The documents waiting on one blob's content.
type WaitingByHash = HashMap<Hash, HashSet<(NamespaceId, String)>>;

#[derive(Clone, Default)]
pub struct WaitingContent {
    waiting: Arc<Mutex<WaitingByHash>>,
    /// Asks content recovery for exactly the hash a new wait named.
    recovery: Option<RecoveryQueue>,
}

impl WaitingContent {
    /// A waiting set whose new waits request their exact hash from `recovery`.
    ///
    /// A wait is registered by whichever stage discovered that a document needs
    /// content — extraction, index reconciliation or a peer entry — so this is
    /// how all of them ask for the bytes without knowing about recovery. The
    /// request names the hash; registering a wait never scans the collection.
    pub(crate) fn with_recovery(recovery: RecoveryQueue) -> Self {
        Self {
            waiting: Arc::default(),
            recovery: Some(recovery),
        }
    }

    /// Record that `document` needs `hash`'s content.
    pub async fn wait(&self, hash: &str, namespace: NamespaceId, document: String) {
        let Ok(hash) = hash.parse::<Hash>() else {
            return;
        };
        let inserted = self
            .waiting
            .lock()
            .await
            .entry(hash)
            .or_default()
            .insert((namespace, document));

        // A repeated wait for content already being requested adds no work.
        if inserted {
            if let Some(recovery) = &self.recovery {
                recovery.request_hashes(namespace, [hash]);
            }
        }
    }

    /// Take every document waiting on `hash`.
    pub async fn release(&self, hash: Hash) -> Vec<(NamespaceId, String)> {
        self.waiting
            .lock()
            .await
            .remove(&hash)
            .map(|waiting| waiting.into_iter().collect())
            .unwrap_or_default()
    }

    /// Take the documents in `namespace` waiting on `hash`.
    ///
    /// One blob's content can be needed by documents in more than one
    /// collection; releasing it for one collection leaves the other's waits
    /// waiting for the event in their own namespace.
    pub async fn release_in(&self, namespace: NamespaceId, hash: Hash) -> Vec<String> {
        let mut waiting = self.waiting.lock().await;
        let Some(documents) = waiting.get_mut(&hash) else {
            return Vec::new();
        };
        let released: Vec<String> = documents
            .iter()
            .filter(|(waiter, _)| *waiter == namespace)
            .map(|(_, document)| document.clone())
            .collect();
        documents.retain(|(waiter, _)| *waiter != namespace);
        if documents.is_empty() {
            waiting.remove(&hash);
        }
        released
    }

    /// The content hashes `namespace`'s documents are waiting for.
    pub async fn hashes_for(&self, namespace: NamespaceId) -> Vec<Hash> {
        self.waiting
            .lock()
            .await
            .iter()
            .filter(|(_, documents)| documents.iter().any(|(waiter, _)| *waiter == namespace))
            .map(|(hash, _)| *hash)
            .collect()
    }

    /// Forget every document waiting on content in `namespace`.
    ///
    /// A deleted collection's waits would otherwise be released by content
    /// that can no longer be reconciled.
    pub async fn forget_namespace(&self, namespace: NamespaceId) {
        let mut waiting = self.waiting.lock().await;
        waiting.retain(|_, documents| {
            documents.retain(|(waiter, _)| *waiter != namespace);
            !documents.is_empty()
        });
    }

    /// Whether nothing is waiting.
    pub async fn is_empty(&self) -> bool {
        self.waiting.lock().await.is_empty()
    }

    /// How many documents are waiting, for tests and diagnostics.
    pub async fn len(&self) -> usize {
        self.waiting.lock().await.values().map(HashSet::len).sum()
    }
}

/// Spawn the extract worker.
///
/// One file is extracted at a time per app: Xberg has internal parallelism, and
/// a second concurrent extraction would only compete for the same cores and
/// memory. The bytes handed over are exactly the bytes that were stored, plus
/// the basename the original was imported under.
///
/// The returned task finishes after cancelling: a queue wait stops at once, and
/// an extraction already in flight is abandoned without publishing, so its
/// result is re-derived from the collection's records by the next start instead
/// of being written into a store that may be closing.
pub fn spawn_extract_worker(
    queue: ExtractQueue,
    storage: Arc<RwLock<Storage>>,
    index_queue: IndexQueue,
    waiting: WaitingContent,
    progress: ProgressTracker,
    cancel: CancellationToken,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        tracing::debug!("Extract worker started");

        loop {
            let job = tokio::select! {
                biased;
                _ = cancel.cancelled() => break,
                job = queue.recv() => match job {
                    Some(job) => job,
                    None => break,
                },
            };
            let collection_id = job.namespace_id.to_string();

            progress.start(&collection_id, Stage::Extract).await;

            let result = extract_document(
                &storage,
                &waiting,
                &index_queue,
                job.namespace_id,
                &job.document_id,
                job.retry_failed,
                &cancel,
            )
            .await;

            queue.finish(&job).await;

            match result {
                Ok(ExtractStep::Abandoned) => {
                    tracing::debug!(document_id = %job.document_id, "Extraction abandoned at shutdown");
                    progress.finish_ok(&collection_id, Stage::Extract).await;
                    break;
                }
                Ok(ExtractStep::Finished) => {
                    progress.finish_ok(&collection_id, Stage::Extract).await;
                }
                Err(e) => {
                    tracing::error!(document_id = %job.document_id, error = %e, "Extract failed");
                    progress.finish_err(&collection_id, Stage::Extract).await;
                }
            }
        }

        tracing::debug!("Extract worker stopped");
    })
}

/// Whether one extraction job reached its end or was abandoned at shutdown.
enum ExtractStep {
    /// The job finished and any outcome it produced was published.
    Finished,
    /// Cancellation stopped the extractor before it produced a result.
    Abandoned,
}

/// Extract one document and publish its result.
///
/// Cancellation drops the extractor future before any result exists, so nothing
/// the dependency may still be doing internally can reach storage through this
/// job: publication is decided only from the future's returned value. Once a
/// result exists, publishing it is not cancelled — shutdown waits for the
/// worker, and storage stays open until it does — so a completed extraction is
/// either published complete or not published at all.
///
/// A verdict about the input — too large, unsupported, corrupt — is published
/// as the document's `Failed` result, not reported as a pipeline failure. A
/// storage error is the operational failure and propagates.
#[allow(clippy::too_many_arguments)]
async fn extract_document(
    storage: &RwLock<Storage>,
    waiting: &WaitingContent,
    index_queue: &IndexQueue,
    namespace_id: NamespaceId,
    document_id: &str,
    retry_failed: bool,
    cancel: &CancellationToken,
) -> anyhow::Result<ExtractStep> {
    let input = {
        let storage = storage.read().await;
        storage
            .extraction_input(namespace_id, document_id, retry_failed)
            .await?
    };

    let (name, bytes) = match input {
        ExtractionInput::Idle(reason) => {
            tracing::debug!(document_id = %document_id, reason, "No extraction work");
            return Ok(ExtractStep::Finished);
        }
        ExtractionInput::Waiting { hash } => {
            tracing::debug!(document_id = %document_id, "Waiting for the original's content");
            waiting
                .wait(&hash, namespace_id, document_id.to_string())
                .await;
            return Ok(ExtractStep::Finished);
        }
        ExtractionInput::TooLarge { len } => {
            let message =
                format!("{len} bytes exceeds the {MAX_ORIGINAL_BYTES}-byte extraction limit");
            let storage = storage.read().await;
            storage
                .commit_failure(namespace_id, document_id, FailureKind::TooLarge, &message)
                .await?;
            drop(storage);
            index_queue
                .enqueue(namespace_id, document_id.to_string())
                .await;
            return Ok(ExtractStep::Finished);
        }
        ExtractionInput::Source { name, bytes } => (name, bytes),
    };

    // The storage lock is not held across extraction: it is the one operation
    // that may take seconds, and nothing else may be blocked by it. Only the
    // extractor future is cancelled; its returned outcome is what publication
    // is decided from.
    let outcome = tokio::select! {
        biased;
        _ = cancel.cancelled() => return Ok(ExtractStep::Abandoned),
        outcome = extract(bytes, &name) => outcome,
    };

    {
        let storage = storage.read().await;
        match outcome {
            Ok(extraction) => {
                tracing::info!(document_id = %document_id, name = %name, "Extracted document");
                storage
                    .commit_extraction(namespace_id, document_id, extraction)
                    .await?;
            }
            Err(error) => {
                let kind = error.failure_kind();
                tracing::warn!(
                    document_id = %document_id,
                    name = %name,
                    kind = kind.label(),
                    "Extraction failed: {error}"
                );
                storage
                    .commit_failure(namespace_id, document_id, kind, &error.to_string())
                    .await?;
            }
        }
    }

    index_queue
        .enqueue(namespace_id, document_id.to_string())
        .await;
    Ok(ExtractStep::Finished)
}

/// How many index jobs one worker reconciles per milli write batch.
///
/// Rebuilding a collection after a restart touches many documents at once;
/// batching their writes keeps that rebuild from costing one index transaction
/// per document.
const INDEX_BATCH: usize = 32;

/// Spawn the index worker.
///
/// One worker that reconciles documents' index records with storage: an active
/// document with a published result and local evidence is indexed from its
/// complete plain text, and anything else loses its record. Rebuilding the
/// index this way never extracts anything.
///
/// A document whose result is published but whose evidence bytes have not
/// arrived is not indexed yet; the worker records what it is waiting for, and
/// the content-ready event releases it. Numbers and counts are never invented
/// for content that is still downloading.
///
/// The returned task finishes after cancelling; a batch already being written
/// is abandoned, and the index is rebuilt from storage's records by the next
/// start.
pub fn spawn_index_worker(
    queue: IndexQueue,
    storage: Arc<RwLock<Storage>>,
    index_worker: IndexWorkerHandle,
    waiting: WaitingContent,
    progress: ProgressTracker,
    cancel: CancellationToken,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        tracing::debug!("Index worker started");

        loop {
            let first = tokio::select! {
                biased;
                _ = cancel.cancelled() => break,
                job = queue.recv() => job,
            };
            let Some(first) = first else {
                break;
            };

            let mut jobs = vec![first];
            while jobs.len() < INDEX_BATCH {
                let Some(job) = queue.try_recv().await else {
                    break;
                };
                jobs.push(job);
            }

            tokio::select! {
                biased;
                _ = cancel.cancelled() => break,
                () = reconcile_batch(&storage, &index_worker, &waiting, &progress, jobs) => {}
            }
        }

        tracing::debug!("Index worker stopped");
    })
}

/// Bring one batch of documents' index records in line with storage.
async fn reconcile_batch(
    storage: &RwLock<Storage>,
    index_worker: &IndexWorkerHandle,
    waiting: &WaitingContent,
    progress: &ProgressTracker,
    jobs: Vec<IndexJob>,
) {
    for job in &jobs {
        progress
            .start(&job.namespace_id.to_string(), Stage::Index)
            .await;
    }

    let mut to_index: Vec<(usize, DocumentToIndex)> = Vec::with_capacity(jobs.len());
    let mut to_evict: Vec<(usize, String, String)> = Vec::new();
    let mut failures: Vec<(usize, anyhow::Error)> = Vec::new();

    for (position, job) in jobs.iter().enumerate() {
        match reconcile_document(storage, index_worker, waiting, job).await {
            Ok(Reconciled::Index(document)) => to_index.push((position, document)),
            Ok(Reconciled::Evict {
                collection_id,
                document_id,
            }) => to_evict.push((position, collection_id, document_id)),
            Ok(Reconciled::Idle) => {}
            Err(error) => failures.push((position, error)),
        }
    }

    let mut outcome: Vec<Option<anyhow::Error>> = (0..jobs.len()).map(|_| None).collect();

    if !to_index.is_empty() {
        let positions: Vec<usize> = to_index.iter().map(|(position, _)| *position).collect();
        let documents = to_index.into_iter().map(|(_, document)| document).collect();
        if let Err(error) = index_worker.index_documents(documents).await {
            let message = anyhow::anyhow!("indexing failed: {error}");
            for position in positions {
                outcome[position] = Some(anyhow::anyhow!(message.to_string()));
            }
        }
    }

    // Evictions are grouped so one collection costs one write transaction
    // instead of one per document.
    let mut evictions: std::collections::HashMap<String, (Vec<String>, Vec<usize>)> =
        std::collections::HashMap::new();
    for (position, collection_id, document_id) in to_evict {
        let group = evictions.entry(collection_id).or_default();
        group.0.push(document_id);
        group.1.push(position);
    }
    for (collection_id, (document_ids, positions)) in evictions {
        if let Err(error) = index_worker
            .delete_documents(collection_id.clone(), document_ids)
            .await
        {
            let message = anyhow::anyhow!("evicting index records failed: {error}");
            for position in positions {
                outcome[position] = Some(anyhow::anyhow!(message.to_string()));
            }
        }
    }

    for (position, error) in failures {
        outcome[position] = Some(error);
    }

    for (job, outcome) in jobs.iter().zip(outcome) {
        let collection_id = job.namespace_id.to_string();
        match outcome {
            None => progress.finish_ok(&collection_id, Stage::Index).await,
            Some(error) => {
                tracing::error!(document_id = %job.document_id, error = %error, "Index failed");
                progress.finish_err(&collection_id, Stage::Index).await;
            }
        }
    }
}

/// What one document's index record needs.
enum Reconciled {
    /// The record is already what storage says it should be.
    Idle,
    /// Index this document from its published evidence.
    Index(DocumentToIndex),
    /// Remove the document's index record.
    Evict {
        collection_id: String,
        document_id: String,
    },
}

/// What one document's index record needs, read from storage and the index.
///
/// The decision compares the record's indexed revision and filename with the
/// document's current ones, so an unchanged record is never rewritten. A
/// published result whose evidence bytes have not arrived registers the wait
/// that will bring this document back when they do.
async fn reconcile_document(
    storage: &RwLock<Storage>,
    index_worker: &IndexWorkerHandle,
    waiting: &WaitingContent,
    job: &IndexJob,
) -> anyhow::Result<Reconciled> {
    let namespace_id = job.namespace_id;
    let document_id = job.document_id.as_str();
    let collection_id = namespace_id.to_string();
    let evict = || Reconciled::Evict {
        collection_id: collection_id.clone(),
        document_id: document_id.to_string(),
    };

    let head = {
        let storage = storage.read().await;
        storage.document_head(namespace_id, document_id).await?
    };

    let Some(head) = head else {
        return Ok(evict());
    };
    // Records whose content has not arrived are grouped by the hash they need:
    // the content-ready event releases exactly this document. A restart
    // reaches the same waits from the collection's entries, so no durable job
    // list is needed.
    for hash in head.awaiting_content() {
        waiting
            .wait(hash, namespace_id, document_id.to_string())
            .await;
    }
    if !head.is_active() {
        return Ok(evict());
    }
    let (Some(record), ResultState::Ready { revision, .. }) = (&head.record, &head.result) else {
        // No membership record, no result, a recorded failure or a result
        // whose content has not arrived: nothing can be indexed from this.
        return Ok(evict());
    };

    // Compare with the index before reading the evidence: a record that is
    // already current never costs another evidence read or write.
    if index_worker
        .indexed_identity(&collection_id, document_id)
        .await?
        .as_ref()
        == Some(&(revision.clone(), record.name.clone()))
    {
        return Ok(Reconciled::Idle);
    }

    let evidence = {
        let storage = storage.read().await;
        storage.evidence(namespace_id, &head).await?
    };
    let Some(evidence) = evidence else {
        // The result is published but its evidence bytes are not local. Wait
        // for exactly that hash rather than indexing an empty document, and
        // evict any record from older evidence.
        if let Some(evidence_hash) = head.evidence() {
            waiting
                .wait(evidence_hash, namespace_id, document_id.to_string())
                .await;
        }
        return Ok(evict());
    };

    Ok(Reconciled::Index(DocumentToIndex {
        id: document_external_id(&collection_id, &head.id),
        document_id: head.id.clone(),
        document_name: record.name.clone(),
        content: evidence.text,
        result_revision: revision.clone(),
        collection_id,
    }))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::sync::mpsc;

    use super::*;
    use crate::storage::{CommitOutcome, ResultState};

    const TEXT_PDF: &[u8] = include_bytes!("../../tests/fixtures/text.pdf");
    const BLANK_PDF: &[u8] = include_bytes!("../../tests/fixtures/blank.pdf");

    struct TestState {
        _temp: tempfile::TempDir,
        storage: Arc<RwLock<Storage>>,
        index: Arc<milli::Index>,
        index_worker: IndexWorkerHandle,
        index_queue: IndexQueue,
        extract_queue: ExtractQueue,
        _progress: ProgressTracker,
        _events: mpsc::UnboundedReceiver<crate::pipeline::AppEvent>,
        namespace: NamespaceId,
    }

    async fn test_state() -> TestState {
        let temp = tempfile::tempdir().unwrap();
        let storage = Arc::new(RwLock::new(
            Storage::open(&temp.path().join("iroh")).await.unwrap(),
        ));
        let index = Arc::new(crate::search::open_index(&temp.path().join("search")).unwrap());
        let index_worker = crate::search::spawn_index_worker(
            index.clone(),
            milli::update::IndexerConfig::default(),
        );
        let (events_tx, events_rx) = mpsc::unbounded_channel();
        let progress = ProgressTracker::new(events_tx, CancellationToken::new());
        let namespace = storage
            .read()
            .await
            .create_collection("Workers")
            .await
            .unwrap()
            .0;
        TestState {
            _temp: temp,
            storage,
            index,
            index_worker,
            index_queue: IndexQueue::new(progress.clone()),
            extract_queue: ExtractQueue::new(progress.clone()),
            _progress: progress,
            _events: events_rx,
            namespace,
        }
    }

    /// Import fixture bytes from a temporary file, as the product path does.
    async fn import(test: &TestState, name: &str, bytes: &[u8]) -> String {
        let path = test._temp.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        test.storage
            .read()
            .await
            .import_original(test.namespace, &path)
            .await
            .unwrap()
            .document
            .id
    }

    fn spawn(test: &TestState, waiting: WaitingContent) {
        spawn_extract_worker(
            test.extract_queue.clone(),
            test.storage.clone(),
            test.index_queue.clone(),
            waiting.clone(),
            test._progress.clone(),
            CancellationToken::new(),
        );
        spawn_index_worker(
            test.index_queue.clone(),
            test.storage.clone(),
            test.index_worker.clone(),
            waiting,
            test._progress.clone(),
            CancellationToken::new(),
        );
    }

    async fn wait_for_result(test: &TestState, document_id: &str) -> ResultState {
        tokio::time::timeout(Duration::from_secs(120), async {
            loop {
                let head = test
                    .storage
                    .read()
                    .await
                    .document_head(test.namespace, document_id)
                    .await
                    .unwrap()
                    .expect("document head");
                if !matches!(head.result, ResultState::Pending) {
                    return head.result;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("extraction never published a result")
    }

    /// An accepted original is extracted, its textual result is published, and
    /// the document becomes searchable through the index worker.
    #[tokio::test(flavor = "multi_thread")]
    async fn extraction_publishes_a_ready_result_and_indexes_it() {
        let test = test_state().await;
        spawn(&test, WaitingContent::default());
        let document_id = import(&test, "text.pdf", TEXT_PDF).await;

        test.extract_queue
            .enqueue(test.namespace, document_id.clone(), false)
            .await;
        let result = wait_for_result(&test, &document_id).await;
        let ResultState::Ready { units, mime, .. } = result else {
            panic!("expected a ready result, got {result:?}");
        };
        assert_eq!(mime, "application/pdf");
        assert_eq!(units.map(|units| units.total), Some(1));

        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                let hits = crate::search::search_index(
                    &test.index,
                    crate::search::SearchParams {
                        query: "digital",
                        limit: 10,
                        offset: 0,
                        collection_id: &test.namespace.to_string(),
                    },
                )
                .unwrap();
                if !hits.hits.is_empty() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the extracted document was not indexed");
    }

    /// A trashed document is never extracted, and a trashed document whose
    /// extraction finishes afterwards stays trashed.
    #[tokio::test(flavor = "multi_thread")]
    async fn trash_wins_over_an_extraction() {
        let test = test_state().await;
        let document_id = import(&test, "text.pdf", TEXT_PDF).await;
        test.storage
            .read()
            .await
            .trash_document(test.namespace, &document_id)
            .await
            .unwrap();

        spawn(&test, WaitingContent::default());
        test.extract_queue
            .enqueue(test.namespace, document_id.clone(), false)
            .await;

        tokio::time::sleep(Duration::from_millis(300)).await;
        let head = test
            .storage
            .read()
            .await
            .document_head(test.namespace, &document_id)
            .await
            .unwrap()
            .unwrap();
        assert!(!head.is_active(), "extraction must not reactivate");
        assert_eq!(head.result, ResultState::Pending);
    }

    /// A blank document is a successful extraction of a blank source.
    #[tokio::test(flavor = "multi_thread")]
    async fn blank_document_is_ready_with_no_invented_text() {
        let test = test_state().await;
        spawn(&test, WaitingContent::default());
        let document_id = import(&test, "blank.pdf", BLANK_PDF).await;
        test.extract_queue
            .enqueue(test.namespace, document_id.clone(), false)
            .await;

        let result = wait_for_result(&test, &document_id).await;
        assert!(matches!(result, ResultState::Ready { .. }));
        let head = test
            .storage
            .read()
            .await
            .document_head(test.namespace, &document_id)
            .await
            .unwrap()
            .unwrap();
        let evidence = test
            .storage
            .read()
            .await
            .evidence(test.namespace, &head)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(evidence.text, "");
        assert!(
            evidence.locations.is_empty(),
            "no Markdown range was reported"
        );
        assert_eq!(evidence.units.map(|units| units.total), Some(1));
    }

    /// Bytes that are not a document publish a `Failed` result, which is a
    /// verdict about the input rather than a pipeline failure.
    #[tokio::test(flavor = "multi_thread")]
    async fn unreadable_input_publishes_a_failed_result() {
        let test = test_state().await;
        spawn(&test, WaitingContent::default());
        let document_id = import(&test, "broken.pdf", b"not a document at all").await;
        test.extract_queue
            .enqueue(test.namespace, document_id.clone(), false)
            .await;

        let result = wait_for_result(&test, &document_id).await;
        let ResultState::Failed { kind, message, .. } = result else {
            panic!("expected a failed result, got {result:?}");
        };
        assert_eq!(kind, FailureKind::Corrupt);
        assert!(!message.is_empty());

        let head = test
            .storage
            .read()
            .await
            .document_head(test.namespace, &document_id)
            .await
            .unwrap()
            .unwrap();
        assert!(head.is_active(), "a failed extraction keeps membership");
    }

    /// Publish a membership record for bytes that are not in the blob store,
    /// as a peer's entry looks before its content has been downloaded.
    async fn membership_without_content(
        storage: &RwLock<Storage>,
        namespace: NamespaceId,
        name: &str,
    ) -> String {
        use crate::storage::{blob_key, doc_key, DocumentRecord, Membership};

        let storage = storage.read().await;
        let bytes = b"content that has not arrived";
        let document_id = Hash::new(bytes).to_hex();

        let record = DocumentRecord {
            name: name.to_string(),
            imported_by: storage.author_id(),
            imported_at: chrono::Utc::now().to_rfc3339(),
            membership: Membership::Active,
        };
        let record_bytes = serde_json::to_vec(&record).unwrap();
        let record_blob = storage.blobs.add_slice(&record_bytes).await.unwrap();
        storage
            .blobs
            .tags()
            .set(record_blob.hash.to_string(), record_blob.hash_and_format())
            .await
            .unwrap();

        let doc = storage.docs().open(namespace).await.unwrap().unwrap();
        doc.set_hash(
            storage.author_id(),
            blob_key(&document_id).into_bytes(),
            Hash::new(bytes),
            bytes.len() as u64,
        )
        .await
        .unwrap();
        doc.set_hash(
            storage.author_id(),
            doc_key(&document_id).into_bytes(),
            record_blob.hash,
            record_bytes.len() as u64,
        )
        .await
        .unwrap();
        doc.close().await.unwrap();

        document_id
    }

    /// A document whose original's content has not arrived waits, publishes
    /// nothing, and is released when the content lands.
    #[tokio::test(flavor = "multi_thread")]
    async fn missing_content_waits_instead_of_failing() {
        let test = test_state().await;
        let document_id =
            membership_without_content(&test.storage, test.namespace, "text.pdf").await;

        let waiting = WaitingContent::default();
        spawn(&test, waiting.clone());
        test.extract_queue
            .enqueue(test.namespace, document_id.clone(), false)
            .await;

        tokio::time::timeout(Duration::from_secs(30), async {
            while waiting.len().await == 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the missing content was not recorded as a wait");

        let head = test
            .storage
            .read()
            .await
            .document_head(test.namespace, &document_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            head.result,
            ResultState::Pending,
            "a missing download is not an extraction failure"
        );
        assert_eq!(
            waiting.release(document_id.parse().unwrap()).await.len(),
            1,
            "the wait is grouped by the hash that is needed"
        );
    }

    /// A published result whose evidence bytes have not arrived is not
    /// indexed: the worker waits for exactly that content, and indexes the
    /// document once it lands.
    #[tokio::test(flavor = "multi_thread")]
    async fn evidence_that_has_not_arrived_is_waited_for_and_then_indexed() {
        use crate::storage::{
            blob_key, doc_key, result_key, DocumentRecord, Membership, ResultRecord,
        };

        let test = test_state().await;
        let waiting = WaitingContent::default();
        spawn(&test, waiting.clone());

        let evidence_bytes = serde_json::to_vec(&crate::storage::Evidence {
            text: "the evidence text that arrives later".to_string(),
            units: None,
            locations: Vec::new(),
            figures: Vec::new(),
            diagnostics: Default::default(),
        })
        .unwrap();
        let evidence_hash = Hash::new(&evidence_bytes);
        let document_id = Hash::new(b"peer document").to_hex();

        // A peer's records, published before the evidence content arrives.
        {
            let storage = test.storage.read().await;
            let record_bytes = serde_json::to_vec(&DocumentRecord {
                name: "peer.txt".to_string(),
                imported_by: storage.author_id(),
                imported_at: chrono::Utc::now().to_rfc3339(),
                membership: Membership::Active,
            })
            .unwrap();
            let record_blob = storage.blobs.add_slice(&record_bytes).await.unwrap();
            let result_bytes = serde_json::to_vec(&ResultRecord::Ready {
                evidence: evidence_hash.to_hex(),
                mime: "text/plain".to_string(),
                units: None,
            })
            .unwrap();
            let result_blob = storage.blobs.add_slice(&result_bytes).await.unwrap();

            let doc = storage.docs().open(test.namespace).await.unwrap().unwrap();
            doc.set_hash(
                storage.author_id(),
                doc_key(&document_id).into_bytes(),
                record_blob.hash,
                record_bytes.len() as u64,
            )
            .await
            .unwrap();
            doc.set_hash(
                storage.author_id(),
                result_key(&document_id).into_bytes(),
                result_blob.hash,
                result_bytes.len() as u64,
            )
            .await
            .unwrap();
            doc.set_hash(
                storage.author_id(),
                blob_key(&document_id).into_bytes(),
                Hash::new(b"peer document"),
                b"peer document".len() as u64,
            )
            .await
            .unwrap();
            doc.close().await.unwrap();
        }

        test.index_queue
            .enqueue(test.namespace, document_id.clone())
            .await;

        tokio::time::timeout(Duration::from_secs(30), async {
            while waiting.len().await == 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the missing evidence was not recorded as a wait");

        let collection_id = test.namespace.to_string();
        let external_id = crate::search::document_external_id(&collection_id, &document_id);
        assert!(
            crate::search::get_indexed_document_by_external_id(&test.index, &external_id)
                .unwrap()
                .is_none(),
            "a document is not indexed from evidence that has not arrived"
        );
        assert_eq!(
            waiting.release(evidence_hash).await,
            vec![(test.namespace, document_id.clone())],
            "the wait is grouped by the evidence hash the document needs"
        );

        // The content lands, as the peer's blob entry would deliver it.
        let stored = test
            .storage
            .read()
            .await
            .blobs
            .add_slice(&evidence_bytes)
            .await
            .unwrap();
        assert_eq!(stored.hash, evidence_hash);
        test.index_queue
            .enqueue(test.namespace, document_id.clone())
            .await;

        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                if crate::search::get_indexed_document_by_external_id(&test.index, &external_id)
                    .unwrap()
                    .is_some()
                {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the document was not indexed once its evidence arrived");

        let indexed = crate::search::get_indexed_document_by_external_id(&test.index, &external_id)
            .unwrap()
            .unwrap();
        assert_eq!(indexed.content, "the evidence text that arrives later");
        assert_eq!(indexed.document_name, "peer.txt");
    }

    /// Index reconciliation evicts a record as soon as the document is trashed.
    #[tokio::test(flavor = "multi_thread")]
    async fn trash_evicts_the_index_record_without_extracting() {
        let test = test_state().await;
        spawn(&test, WaitingContent::default());
        let document_id = import(&test, "text.pdf", TEXT_PDF).await;
        test.extract_queue
            .enqueue(test.namespace, document_id.clone(), false)
            .await;
        wait_for_result(&test, &document_id).await;

        let collection_id = test.namespace.to_string();
        let external_id = crate::search::document_external_id(&collection_id, &document_id);
        tokio::time::timeout(Duration::from_secs(30), async {
            while crate::search::get_indexed_document_by_external_id(&test.index, &external_id)
                .unwrap()
                .is_none()
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the ready document was not indexed");

        test.storage
            .read()
            .await
            .trash_document(test.namespace, &document_id)
            .await
            .unwrap();
        test.index_queue
            .enqueue(test.namespace, document_id.clone())
            .await;
        tokio::time::timeout(Duration::from_secs(30), async {
            while crate::search::get_indexed_document_by_external_id(&test.index, &external_id)
                .unwrap()
                .is_some()
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("trashing did not evict the index record");

        assert_eq!(
            test.storage
                .read()
                .await
                .commit_extraction(
                    test.namespace,
                    &document_id,
                    crate::extraction::Extraction {
                        mime: "application/pdf".into(),
                        text: "late".into(),
                        units: None,
                        locations: Vec::new(),
                        figures: Vec::new(),
                        diagnostics: Default::default(),
                    },
                )
                .await
                .unwrap(),
            CommitOutcome::Written
        );
        let head = test
            .storage
            .read()
            .await
            .document_head(test.namespace, &document_id)
            .await
            .unwrap()
            .unwrap();
        assert!(!head.is_active(), "a late result cannot reactivate");
    }
}
