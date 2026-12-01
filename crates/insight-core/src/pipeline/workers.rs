//! Worker pools for the pipeline's stages.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use anyhow::Context;
use tokio::sync::{mpsc, Mutex, RwLock};
use tokio_util::sync::CancellationToken;

use iroh_blobs::Hash;
use iroh_docs::NamespaceId;

use crate::extraction::{extract, FailureKind, MAX_ORIGINAL_BYTES};
use crate::search::{document_external_id, DocumentToIndex, IndexWorkerHandle};
use crate::storage::{ExtractionInput, Storage};

use super::extract_queue::ExtractQueue;
use super::index_queue::IndexQueue;
use super::progress::ProgressTracker;
use super::types::Stage;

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
#[derive(Clone, Default)]
pub struct WaitingContent {
    waiting: Arc<Mutex<HashMap<Hash, HashSet<(NamespaceId, String)>>>>,
}

impl WaitingContent {
    /// Record that `document` needs `hash`'s content.
    pub async fn wait(&self, hash: &str, namespace: NamespaceId, document: String) {
        let Ok(hash) = hash.parse::<Hash>() else {
            return;
        };
        self.waiting
            .lock()
            .await
            .entry(hash)
            .or_default()
            .insert((namespace, document));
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

    /// How many documents are waiting, for tests and diagnostics.
    pub async fn len(&self) -> usize {
        self.waiting
            .lock()
            .await
            .values()
            .map(HashSet::len)
            .sum()
    }
}

/// Spawn the extract worker.
///
/// One file is extracted at a time per app: Xberg has internal parallelism, and
/// a second concurrent extraction would only compete for the same cores and
/// memory. The bytes handed over are exactly the bytes that were stored, plus
/// the basename the original was imported under.
pub fn spawn_extract_worker(
    queue: ExtractQueue,
    storage: Arc<RwLock<Storage>>,
    index_queue: IndexQueue,
    waiting: WaitingContent,
    progress: ProgressTracker,
    cancel: CancellationToken,
) {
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
            )
            .await;

            queue.finish(&job).await;

            match result {
                Ok(()) => progress.finish_ok(&collection_id, Stage::Extract).await,
                Err(e) => {
                    tracing::error!(document_id = %job.document_id, error = %e, "Extract failed");
                    progress.finish_err(&collection_id, Stage::Extract).await;
                }
            }
        }

        tracing::debug!("Extract worker stopped");
    });
}

/// Extract one document and publish its result.
///
/// A verdict about the input — too large, unsupported, corrupt — is published
/// as the document's `Failed` result, not reported as a pipeline failure. A
/// storage error is the operational failure and propagates.
async fn extract_document(
    storage: &RwLock<Storage>,
    waiting: &WaitingContent,
    index_queue: &IndexQueue,
    namespace_id: NamespaceId,
    document_id: &str,
    retry_failed: bool,
) -> anyhow::Result<()> {
    let input = {
        let storage = storage.read().await;
        storage
            .extraction_input(namespace_id, document_id, retry_failed)
            .await?
    };

    let (name, bytes) = match input {
        ExtractionInput::Idle(reason) => {
            tracing::debug!(document_id = %document_id, reason, "No extraction work");
            return Ok(());
        }
        ExtractionInput::Waiting { hash } => {
            tracing::debug!(document_id = %document_id, "Waiting for the original's content");
            waiting
                .wait(&hash, namespace_id, document_id.to_string())
                .await;
            return Ok(());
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
            return Ok(());
        }
        ExtractionInput::Source { name, bytes } => (name, bytes),
    };

    // The storage lock is not held across extraction: it is the one operation
    // that may take seconds, and nothing else may be blocked by it.
    let outcome = extract(bytes, &name).await;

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
    Ok(())
}

/// Spawn the index worker.
///
/// One worker that reconciles a document's index record with storage: an active
/// document with a published result and local evidence is indexed from its
/// complete plain text, and anything else loses its record. Rebuilding the
/// index this way never extracts anything.
pub fn spawn_index_worker(
    queue: IndexQueue,
    storage: Arc<RwLock<Storage>>,
    index_worker: IndexWorkerHandle,
    progress: ProgressTracker,
    cancel: CancellationToken,
) {
    tokio::spawn(async move {
        tracing::debug!("Index worker started");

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

            progress.start(&collection_id, Stage::Index).await;

            let result = reconcile_document(
                &storage,
                &index_worker,
                job.namespace_id,
                &collection_id,
                &job.document_id,
            )
            .await;

            match result {
                Ok(()) => progress.finish_ok(&collection_id, Stage::Index).await,
                Err(e) => {
                    tracing::error!(document_id = %job.document_id, error = %e, "Index failed");
                    progress.finish_err(&collection_id, Stage::Index).await;
                }
            }
        }

        tracing::debug!("Index worker stopped");
    });
}

/// Bring one document's index record in line with storage.
async fn reconcile_document(
    storage: &RwLock<Storage>,
    index_worker: &IndexWorkerHandle,
    namespace_id: NamespaceId,
    collection_id: &str,
    document_id: &str,
) -> anyhow::Result<()> {
    let resolved = {
        let storage = storage.read().await;
        let head = storage.document_head(namespace_id, document_id).await?;
        let evidence = match &head {
            Some(head) if head.is_active() => storage.evidence(namespace_id, head).await?,
            _ => None,
        };
        head.zip(evidence)
    };

    let Some((head, evidence)) = resolved else {
        index_worker
            .delete_document(collection_id.to_string(), document_id.to_string())
            .await?;
        tracing::debug!(
            document_id = %document_id,
            "Document is not an active, ready member; evicted its index record"
        );
        return Ok(());
    };

    let record = head
        .record
        .as_ref()
        .context("an active document always has a membership record")?;
    let revision = head
        .revision()
        .context("a ready document always has a revision")?
        .to_string();

    let document = DocumentToIndex {
        id: document_external_id(collection_id, &head.id),
        document_id: head.id.clone(),
        document_name: record.name.clone(),
        content: evidence.text,
        result_revision: revision,
        collection_id: collection_id.to_string(),
    };

    index_worker.index_documents(vec![document]).await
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
        let progress = ProgressTracker::new(events_tx);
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
            waiting,
            test._progress.clone(),
            CancellationToken::new(),
        );
        spawn_index_worker(
            test.index_queue.clone(),
            test.storage.clone(),
            test.index_worker.clone(),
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
        assert_eq!(evidence.locations.len(), 1, "the blank page still counts");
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
        let document_id = membership_without_content(&test.storage, test.namespace, "text.pdf").await;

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
