//! Document pipeline: import, extract, index.
//!
//! ```text
//! import_files()
//!       │ stream the original into blobs, then publish membership
//!       ▼
//!   extract worker ──figures, evidence, then the small result──► index worker
//!       │                                                            │
//!       └──── exactly the stored bytes + basename to Xberg ───────────┘
//!                                     project one ready document into milli
//! ```
//!
//! The pipeline owns no durable job state. What to do after a restart is read
//! from the collection's own records: an active document that this node
//! imported and that has no result is pending extraction, and an active
//! document whose published result revision differs from its index record needs
//! indexing. A recorded failure is a verdict about the input and is not retried
//! unless the user explicitly asks for it.

mod extract_queue;
mod index_queue;
mod progress;
mod recovery;
mod types;
mod watcher;
mod workers;

pub use index_queue::IndexQueue;
pub use progress::{PipelineProgress, ProgressTracker, StageProgress};
pub use types::{ExtractJob, IndexJob, Stage};
pub(crate) use watcher::{CollectionWatcher, JobSenders};
pub use workers::WaitingContent;

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;

use futures::StreamExt;
use iroh::Watcher;
use iroh_docs::NamespaceId;
use tokio::sync::{mpsc, RwLock};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::search::{self, IndexWorkerHandle};
use crate::storage::{ResultState, Storage};

use extract_queue::ExtractQueue;
use recovery::{ContentRecovery, RecoveryJobs, RecoveryQueue};
use workers::spawn_extract_worker;

/// Events the pipeline surfaces to the application layer.
///
/// Progress is display state; invalidation says only *that* a peer changed a
/// collection's entries, never what they now contain — listeners re-read
/// storage.
#[derive(Debug, Clone)]
pub enum AppEvent {
    /// Pipeline progress changed for a collection.
    Progress(PipelineProgress),
    /// A peer changed entries in a collection; readers of its listing must
    /// re-read.
    CollectionInvalidated {
        /// The collection that changed.
        namespace: NamespaceId,
    },
    /// Live sharing state changed: one collection's when `namespace` is set,
    /// otherwise the device's network reachability.
    SharingStatusChanged {
        /// The collection whose sharing state changed, if it is one collection.
        namespace: Option<NamespaceId>,
    },
}

/// One file this import accepted, with the document it produced.
#[derive(Debug, Clone)]
pub struct ImportedFile {
    /// The imported path.
    pub path: PathBuf,
    /// The document's original hash.
    pub document_id: String,
    /// Whether these bytes were already a member.
    pub duplicate: bool,
}

/// One file this import could not accept.
#[derive(Debug, Clone)]
pub struct FailedFile {
    /// The path that failed.
    pub path: PathBuf,
    /// Why it failed.
    pub message: String,
}

/// The outcome of an import, file by file.
///
/// A failed file never discards the rest of the batch, and an accepted file is
/// a member even when its extraction later fails.
#[derive(Debug, Clone, Default)]
pub struct ImportReport {
    /// Files this import accepted.
    pub imported: Vec<ImportedFile>,
    /// Files this import could not accept.
    pub failed: Vec<FailedFile>,
}

/// The document pipeline.
pub struct Pipeline {
    storage: Arc<RwLock<Storage>>,
    extract_queue: ExtractQueue,
    index_queue: IndexQueue,
    waiting: WaitingContent,
    watchers: Arc<RwLock<std::collections::HashMap<NamespaceId, CollectionWatcher>>>,
    progress: ProgressTracker,
    events: mpsc::UnboundedSender<AppEvent>,
    recovery: ContentRecovery,
    cancel: CancellationToken,
    /// The tasks this pipeline spawned, joined when it shuts down.
    tasks: std::sync::Mutex<Vec<JoinHandle<()>>>,
    /// Serializes shutdown so concurrent callers all return after the one
    /// performing it has joined every task.
    shutdown: tokio::sync::Mutex<bool>,
}

impl Pipeline {
    /// Create a pipeline over `storage` and a search index worker.
    ///
    /// Spawns the extract worker (one file in flight) and the index worker, and
    /// returns the pipeline with the receiver for application events.
    pub fn new(
        storage: Arc<RwLock<Storage>>,
        index_worker: IndexWorkerHandle,
    ) -> (Self, mpsc::UnboundedReceiver<AppEvent>) {
        let (events, events_rx) = mpsc::unbounded_channel();
        let cancel = CancellationToken::new();
        let progress = ProgressTracker::new(events.clone(), cancel.child_token());

        let extract_queue = ExtractQueue::new(progress.clone());
        let index_queue = IndexQueue::new(progress.clone());
        // Recovery requests are coalesced by collection and hash: a new wait
        // names its exact content, while a neighbor, a finished sync or a
        // reconcile asks for one pending scan of the collection.
        let recovery_queue = RecoveryQueue::default();
        let waiting = WaitingContent::with_recovery(recovery_queue.clone());

        // Relay reachability is display state mirrored by the sharing read
        // model; this task only signals that it changed.
        let relay_watcher =
            spawn_relay_watcher(storage.clone(), events.clone(), cancel.child_token());

        let extract_worker = spawn_extract_worker(
            extract_queue.clone(),
            storage.clone(),
            index_queue.clone(),
            waiting.clone(),
            progress.clone(),
            cancel.child_token(),
        );

        let index_worker = workers::spawn_index_worker(
            index_queue.clone(),
            storage.clone(),
            index_worker,
            waiting.clone(),
            progress.clone(),
            cancel.child_token(),
        );

        let recovery = ContentRecovery::spawn(
            storage.clone(),
            RecoveryJobs {
                extract: extract_queue.clone(),
                index: index_queue.clone(),
                waiting: waiting.clone(),
                events: events.clone(),
            },
            recovery_queue,
            cancel.child_token(),
        );

        tracing::info!("Pipeline started");

        (
            Self {
                storage,
                extract_queue,
                index_queue,
                waiting,
                watchers: Arc::new(RwLock::new(std::collections::HashMap::new())),
                progress,
                events,
                recovery,
                cancel,
                tasks: std::sync::Mutex::new(vec![relay_watcher, extract_worker, index_worker]),
                shutdown: tokio::sync::Mutex::new(false),
            },
            events_rx,
        )
    }

    /// Start watching a collection for peer events.
    ///
    /// Subscribes before returning, so a caller may start sync afterwards
    /// without missing events, and then reconciles the collection it already
    /// holds.
    pub async fn watch(&self, namespace_id: NamespaceId) -> anyhow::Result<()> {
        let mut watchers = self.watchers.write().await;

        if watchers.contains_key(&namespace_id) {
            tracing::debug!(namespace = %namespace_id, "Already watching");
            return Ok(());
        }

        let sharing = self.storage.read().await.sharing().clone();
        let senders = JobSenders {
            extract: self.extract_queue.clone(),
            index: self.index_queue.clone(),
            events: self.events.clone(),
            sharing,
            waiting: self.waiting.clone(),
            recovery: self.recovery.queue(),
        };

        let watcher = CollectionWatcher::spawn(
            namespace_id,
            self.storage.clone(),
            senders,
            self.cancel.child_token(),
        )
        .await?;

        watchers.insert(namespace_id, watcher);
        drop(watchers);
        // A collection can already name content this peer is missing when it is
        // watched again; recovery reconciles it against the collection's entries
        // and asks the peers it is connected to for it.
        self.recovery.reset(namespace_id);
        tracing::info!(namespace = %namespace_id, "Started watching collection");
        Ok(())
    }

    /// Stop watching a collection and wait for its watcher to finish.
    ///
    /// The collection's content waits are dropped with it: nothing that lands
    /// afterwards belongs to a collection this node watches.
    pub async fn unwatch(&self, namespace_id: &NamespaceId) -> anyhow::Result<()> {
        let watcher = self.watchers.write().await.remove(namespace_id);
        if let Some(watcher) = watcher {
            watcher.shutdown().await?;
            tracing::info!(namespace = %namespace_id, "Stopped watching collection");
        }
        // Recovery may be holding this collection's replica or downloading its
        // content. Cancelling its pass and waiting for it here is what makes
        // deleting the collection safe immediately after this returns.
        self.recovery.forget(*namespace_id).await;
        self.waiting.forget_namespace(*namespace_id).await;
        Ok(())
    }

    /// Import files into a collection.
    ///
    /// Each file is streamed into blobs, its `blob/` entry published, and its
    /// membership written. An accepted file is a member from that moment on and
    /// its extraction follows independently; a rejected file is reported and
    /// the rest of the batch continues.
    pub async fn import_files(
        &self,
        namespace_id: NamespaceId,
        paths: Vec<PathBuf>,
    ) -> ImportReport {
        let collection_id = namespace_id.to_string();
        let mut report = ImportReport::default();

        for path in paths {
            self.progress.enqueue(&collection_id, Stage::Store).await;
            self.progress.start(&collection_id, Stage::Store).await;

            let result = {
                let storage = self.storage.read().await;
                storage.import_original(namespace_id, &path).await
            };

            match result {
                Ok(outcome) => {
                    self.progress.finish_ok(&collection_id, Stage::Store).await;
                    let document_id = outcome.document.id.clone();
                    // Both stages are queued before this file settles, so
                    // progress never reports the pipeline idle in between. A
                    // duplicate that already has a result makes the extraction
                    // job a cheap no-op.
                    self.extract_queue
                        .enqueue(namespace_id, document_id.clone(), false)
                        .await;
                    self.index_queue
                        .enqueue(namespace_id, document_id.clone())
                        .await;
                    report.imported.push(ImportedFile {
                        path,
                        document_id,
                        duplicate: outcome.duplicate,
                    });
                }
                Err(error) => {
                    self.progress.finish_err(&collection_id, Stage::Store).await;
                    tracing::warn!(path = %path.display(), error = %error, "Import failed");
                    report.failed.push(FailedFile {
                        path,
                        message: error.to_string(),
                    });
                }
            }
        }

        report
    }

    /// Queue the work a collection still needs after startup or a re-import.
    ///
    /// Reads the collection's lightweight heads — membership and result records
    /// only — and compares the result revisions with the index's. Active
    /// documents this node imported that have no result are queued for
    /// extraction; active documents whose published revision is not the indexed
    /// one are queued for indexing; index records with no active, ready
    /// document are queued for eviction. No extraction body or image is read,
    /// and a rebuild therefore never re-extracts.
    pub async fn resume_collection(
        &self,
        namespace_id: NamespaceId,
        index: &milli::Index,
    ) -> anyhow::Result<()> {
        let collection_id = namespace_id.to_string();
        let author = self.storage.read().await.author_id();
        let heads = self
            .storage
            .read()
            .await
            .document_heads(namespace_id)
            .await?;
        let indexed = search::indexed_identities(index, &collection_id)?;

        let mut current: HashSet<String> = HashSet::new();
        for head in &heads {
            // A document whose records are still arriving waits for exactly
            // the content it needs; its wait is released by that content.
            let awaiting = head.awaiting_content();
            if !awaiting.is_empty() {
                for hash in awaiting {
                    self.waiting.wait(hash, namespace_id, head.id.clone()).await;
                }
                continue;
            }
            if !head.is_active() {
                continue;
            }
            match &head.result {
                ResultState::Ready { revision, .. } => {
                    current.insert(head.id.clone());
                    let expected = head
                        .record
                        .as_ref()
                        .map(|record| (revision.clone(), record.name.clone()));
                    if indexed.get(&head.id) != expected.as_ref() {
                        self.index_queue
                            .enqueue(namespace_id, head.id.clone())
                            .await;
                    }
                }
                ResultState::Pending => {
                    let owned = head
                        .record
                        .as_ref()
                        .is_some_and(|record| record.imported_by == author);
                    if owned {
                        self.extract_queue
                            .enqueue(namespace_id, head.id.clone(), false)
                            .await;
                    }
                }
                _ => {}
            }
        }

        for document_id in indexed.keys().filter(|id| !current.contains(*id)) {
            self.index_queue
                .enqueue(namespace_id, document_id.clone())
                .await;
        }

        // The collection's entries are the list of content this peer may be
        // missing; recovery reconciles them and asks the connected peers for it.
        self.recovery.request_scan(namespace_id);

        Ok(())
    }

    /// Trash a document and reconcile its index record.
    ///
    /// Only membership changes: the original, its evidence and its figures stay
    /// in the collection and come back on restore without extracting anything.
    pub async fn trash_document(
        &self,
        namespace_id: NamespaceId,
        document_id: &str,
    ) -> anyhow::Result<()> {
        {
            let storage = self.storage.read().await;
            storage.trash_document(namespace_id, document_id).await?;
        }
        self.index_queue
            .enqueue(namespace_id, document_id.to_string())
            .await;
        Ok(())
    }

    /// Restore a trashed document and reconcile its index record.
    pub async fn restore_document(
        &self,
        namespace_id: NamespaceId,
        document_id: &str,
    ) -> anyhow::Result<()> {
        {
            let storage = self.storage.read().await;
            storage.restore_document(namespace_id, document_id).await?;
        }
        self.index_queue
            .enqueue(namespace_id, document_id.to_string())
            .await;
        Ok(())
    }

    /// Re-extract a document whose extraction failed.
    ///
    /// This is the explicit retry a user asks for; nothing retries a recorded
    /// failure on its own.
    pub async fn retry_extraction(
        &self,
        namespace_id: NamespaceId,
        document_id: &str,
    ) -> anyhow::Result<()> {
        self.require_local_original(
            namespace_id,
            document_id,
            |result| matches!(result, ResultState::Failed { .. }),
            "has no failed extraction to retry",
        )
        .await?;
        self.extract_queue
            .enqueue(namespace_id, document_id.to_string(), true)
            .await;
        Ok(())
    }

    /// Explicitly extract a pending original whose importer is unavailable.
    pub async fn process_pending(
        &self,
        namespace_id: NamespaceId,
        document_id: &str,
    ) -> anyhow::Result<()> {
        self.require_local_original(
            namespace_id,
            document_id,
            |result| matches!(result, ResultState::Pending),
            "has no pending extraction",
        )
        .await?;
        self.extract_queue
            .enqueue(namespace_id, document_id.to_string(), false)
            .await;
        Ok(())
    }

    /// Check that a document is an active member with local bytes and the
    /// expected result state before queuing explicit work.
    async fn require_local_original(
        &self,
        namespace_id: NamespaceId,
        document_id: &str,
        accepts: impl Fn(&ResultState) -> bool,
        expectation: &str,
    ) -> anyhow::Result<()> {
        let storage = self.storage.read().await;
        let head = storage
            .document_head(namespace_id, document_id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("document {document_id} is not in this collection"))?;
        anyhow::ensure!(
            head.is_active(),
            "document {document_id} is not an active member"
        );
        anyhow::ensure!(
            accepts(&head.result),
            "document {document_id} {expectation}"
        );
        anyhow::ensure!(
            storage.blob_available(document_id).await?,
            "document {document_id}'s original has not been downloaded yet"
        );
        Ok(())
    }

    /// Progress for one collection.
    pub async fn get_progress(&self, collection_id: &str) -> Option<PipelineProgress> {
        self.progress.get(collection_id).await
    }

    /// Progress for every collection with work in flight.
    pub async fn get_all_progress(&self) -> Vec<PipelineProgress> {
        self.progress.get_all_active().await
    }

    /// The progress tracker, for tests and diagnostics.
    pub fn progress_tracker(&self) -> &ProgressTracker {
        &self.progress
    }

    /// Stop the pipeline's workers and watchers.
    ///
    /// This only asks them to stop; [`Self::shutdown_and_join`] also waits for
    /// them, which is what a caller that is about to close storage needs.
    pub fn shutdown(&self) {
        self.cancel.cancel();
        tracing::info!("Pipeline shutdown requested");
    }

    /// Stop the pipeline and wait until every task it spawned has finished.
    ///
    /// Watchers close their collection replicas first, then content recovery
    /// stops (abandoning a download in flight), then the workers stop; nothing
    /// this pipeline started can read or write storage after this returns, so
    /// a caller may close storage immediately afterwards. A concurrent caller
    /// waits for the one performing the shutdown, so it too returns only after
    /// the tasks are joined. Queue contents are not drained: the work they
    /// describe is re-derived from the collection's records by the next start,
    /// which is why the pipeline keeps no durable job state.
    pub async fn shutdown_and_join(&self) -> anyhow::Result<()> {
        let mut done = self.shutdown.lock().await;
        if *done {
            return Ok(());
        }

        self.cancel.cancel();

        let watchers = std::mem::take(&mut *self.watchers.write().await);
        for (namespace_id, watcher) in watchers {
            if let Err(error) = watcher.shutdown().await {
                tracing::warn!(
                    namespace = %namespace_id,
                    error = %error,
                    "Failed to stop a collection watcher"
                );
            }
        }

        self.recovery.shutdown().await?;

        let tasks = std::mem::take(&mut *self.tasks.lock().expect("pipeline task lock poisoned"));
        for task in tasks {
            task.await
                .map_err(|error| anyhow::anyhow!("pipeline task failed: {error}"))?;
        }

        self.progress.shutdown().await?;

        *done = true;
        tracing::info!("Pipeline shut down");
        Ok(())
    }
}

impl Drop for Pipeline {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

/// Decide the work a batch of changed documents needs and queue it.
///
/// A document with no membership, a trashed document, a published result or a
/// recorded failure only needs index reconciliation. An active document with no
/// result needs extraction when this node imported it; a document imported by a
/// peer is not extracted here.
///
/// The batch's heads are read in one replica open, so a sync burst costs one
/// read of storage instead of one per touched document.
pub(crate) async fn schedule_documents(
    storage: &RwLock<Storage>,
    extract: &ExtractQueue,
    index: &IndexQueue,
    namespace_id: NamespaceId,
    document_ids: &[String],
) {
    let (heads, author) = {
        let storage = storage.read().await;
        let heads = storage.document_heads_for(namespace_id, document_ids).await;
        (heads, storage.author_id())
    };
    let heads = match heads {
        Ok(heads) => heads,
        Err(error) => {
            tracing::warn!(
                namespace = %namespace_id,
                documents = document_ids.len(),
                error = %error,
                "Failed to read documents' heads while scheduling work"
            );
            return;
        }
    };

    for head in &heads {
        let pending = head.is_active() && matches!(head.result, ResultState::Pending);
        let owned = head
            .record
            .as_ref()
            .is_some_and(|record| record.imported_by == author);
        if pending && owned {
            extract.enqueue(namespace_id, head.id.clone(), false).await;
        }
    }

    // Every touched document needs its index record reconciled, including one
    // whose membership entry is gone; a duplicate enqueue is coalesced.
    for document_id in document_ids {
        index.enqueue(namespace_id, document_id.clone()).await;
    }
}

/// Emit a device-level sharing status change whenever home relay state changes.
fn spawn_relay_watcher(
    storage: Arc<RwLock<Storage>>,
    events: mpsc::UnboundedSender<AppEvent>,
    cancel: CancellationToken,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let statuses = {
            let storage = storage.read().await;
            storage.home_relay_status().stream_updates_only()
        };
        tokio::pin!(statuses);

        loop {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => break,
                status = statuses.next() => {
                    if status.is_none() {
                        break;
                    }
                    if events
                        .send(AppEvent::SharingStatusChanged { namespace: None })
                        .is_err()
                    {
                        break;
                    }
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use milli::update::IndexerConfig;
    use tokio::sync::mpsc;

    use super::*;
    use crate::search::{
        document_external_id, get_indexed_document_by_external_id, indexed_document_ids,
        search_index, SearchParams,
    };
    use crate::storage::{CommitOutcome, ResultState};

    const TEXT_PDF: &[u8] = include_bytes!("../../tests/fixtures/text.pdf");
    const BLANK_PDF: &[u8] = include_bytes!("../../tests/fixtures/blank.pdf");

    struct TestPipeline {
        temp: tempfile::TempDir,
        storage: Arc<RwLock<Storage>>,
        index: Arc<milli::Index>,
        index_worker: IndexWorkerHandle,
        pipeline: Pipeline,
        _events: mpsc::UnboundedReceiver<AppEvent>,
        namespace: NamespaceId,
    }

    async fn test_pipeline() -> TestPipeline {
        let temp = tempfile::tempdir().unwrap();
        let storage = Arc::new(RwLock::new(
            Storage::open(&temp.path().join("iroh")).await.unwrap(),
        ));
        let index = Arc::new(crate::search::open_index(&temp.path().join("search")).unwrap());
        let index_worker =
            crate::search::spawn_index_worker(index.clone(), IndexerConfig::default());
        let (pipeline, events) = Pipeline::new(storage.clone(), index_worker.clone());
        let namespace = storage
            .read()
            .await
            .create_collection("Pipeline")
            .await
            .unwrap()
            .0;
        TestPipeline {
            temp,
            storage,
            index,
            index_worker,
            pipeline,
            _events: events,
            namespace,
        }
    }

    impl TestPipeline {
        fn path(&self, name: &str, bytes: &[u8]) -> PathBuf {
            let path = self.temp.path().join(name);
            std::fs::write(&path, bytes).unwrap();
            path
        }

        fn search(&self, query: &str) -> usize {
            search_index(
                &self.index,
                SearchParams {
                    query,
                    limit: 10,
                    offset: 0,
                    collection_id: &self.namespace.to_string(),
                },
            )
            .unwrap()
            .hits
            .len()
        }

        async fn wait_for_search(&self, query: &str, expected: usize) {
            let deadline = Instant::now() + Duration::from_secs(120);
            loop {
                if self.search(query) == expected {
                    return;
                }
                assert!(
                    Instant::now() < deadline,
                    "search for {query:?} never reached {expected} hits"
                );
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }

        async fn head(&self, document_id: &str) -> crate::storage::DocumentHead {
            self.storage
                .read()
                .await
                .document_head(self.namespace, document_id)
                .await
                .unwrap()
                .expect("document head")
        }

        async fn wait_for_result(&self, document_id: &str) -> ResultState {
            let deadline = Instant::now() + Duration::from_secs(120);
            loop {
                let head = self.head(document_id).await;
                if !matches!(head.result, ResultState::Pending) {
                    return head.result;
                }
                assert!(Instant::now() < deadline, "no result was published");
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
    }

    /// Publish a membership record the way a peer's import leaves it: entries
    /// written under another author, with the peer as the importer.
    async fn write_peer_import(
        storage: &RwLock<Storage>,
        namespace: NamespaceId,
        name: &str,
        bytes: &[u8],
    ) -> String {
        use crate::storage::{blob_key, doc_key, DocumentRecord, Membership};

        let storage = storage.read().await;
        let peer = storage.docs().author_create().await.unwrap();

        let original = storage.blobs.add_slice(bytes).await.unwrap();
        storage
            .blobs
            .tags()
            .set(original.hash.to_string(), original.hash_and_format())
            .await
            .unwrap();
        let document_id = original.hash.to_hex();

        let record = DocumentRecord {
            name: name.to_string(),
            imported_by: peer,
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
            peer,
            blob_key(&document_id).into_bytes(),
            original.hash,
            bytes.len() as u64,
        )
        .await
        .unwrap();
        doc.set_hash(
            peer,
            doc_key(&document_id).into_bytes(),
            record_blob.hash,
            record_bytes.len() as u64,
        )
        .await
        .unwrap();
        doc.close().await.unwrap();

        document_id
    }

    /// One import stores, extracts and indexes a document, and a second import
    /// of the same bytes reports the existing member.
    #[tokio::test(flavor = "multi_thread")]
    async fn import_extracts_indexes_and_reports_duplicates() {
        let test = test_pipeline().await;
        let path = test.path("text.pdf", TEXT_PDF);

        let report = test
            .pipeline
            .import_files(test.namespace, vec![path.clone()])
            .await;
        assert!(report.failed.is_empty(), "{:?}", report.failed);
        assert_eq!(report.imported.len(), 1);
        let document_id = report.imported[0].document_id.clone();
        assert!(!report.imported[0].duplicate);

        test.wait_for_result(&document_id).await;
        test.wait_for_search("digital", 1).await;

        let duplicate = test.pipeline.import_files(test.namespace, vec![path]).await;
        assert_eq!(duplicate.imported.len(), 1);
        assert!(duplicate.imported[0].duplicate);
        assert_eq!(duplicate.imported[0].document_id, document_id);
        assert_eq!(test.search("digital"), 1);
    }

    /// A failed file does not discard the batch.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_bad_file_does_not_discard_the_batch() {
        let test = test_pipeline().await;
        let good = test.path("text.pdf", TEXT_PDF);
        let missing = test.temp.path().join("missing.pdf");

        let report = test
            .pipeline
            .import_files(test.namespace, vec![missing, good])
            .await;
        assert_eq!(report.failed.len(), 1);
        assert_eq!(report.imported.len(), 1);
        assert!(report.failed[0].message.contains("missing.pdf"));
    }

    /// A pending import interrupted before its extraction is finished by the
    /// next startup, from the collection's own records and with no job
    /// database.
    #[tokio::test(flavor = "multi_thread")]
    async fn resume_finishes_an_interrupted_import() {
        let test = test_pipeline().await;
        let path = test.path("text.pdf", TEXT_PDF);

        // Membership without extraction: the import is stored and published,
        // but no worker ever runs.
        let outcome = test
            .storage
            .read()
            .await
            .import_original(test.namespace, &path)
            .await
            .unwrap();
        let document_id = outcome.document.id.clone();
        assert_eq!(
            test.head(&document_id).await.result,
            ResultState::Pending,
            "membership is durable before any extraction"
        );

        test.pipeline
            .resume_collection(test.namespace, &test.index)
            .await
            .unwrap();
        test.wait_for_result(&document_id).await;
        test.wait_for_search("digital", 1).await;
    }

    /// A document whose records have not arrived waits for exactly the content
    /// it needs, with no extraction job and no job database.
    #[tokio::test(flavor = "multi_thread")]
    async fn resume_waits_for_records_that_have_not_arrived() {
        use crate::storage::doc_key;

        let test = test_pipeline().await;
        let document_id = iroh_blobs::Hash::new(b"document whose record is arriving").to_hex();
        let record_hash = iroh_blobs::Hash::new(b"membership record not yet downloaded");
        {
            let storage = test.storage.read().await;
            let doc = storage.docs().open(test.namespace).await.unwrap().unwrap();
            doc.set_hash(
                storage.author_id(),
                doc_key(&document_id).into_bytes(),
                record_hash,
                b"membership record not yet downloaded".len() as u64,
            )
            .await
            .unwrap();
            doc.close().await.unwrap();
        }

        test.pipeline
            .resume_collection(test.namespace, &test.index)
            .await
            .unwrap();

        assert_eq!(
            test.pipeline.waiting.release(record_hash).await,
            vec![(test.namespace, document_id.clone())],
            "the document waits for the membership record's content"
        );
        assert!(
            test.pipeline
                .get_progress(&test.namespace.to_string())
                .await
                .is_none(),
            "waiting for content is not pipeline work"
        );
    }

    /// A document imported by a peer is not extracted locally, but is indexed
    /// once its result arrives.
    #[tokio::test(flavor = "multi_thread")]
    async fn resume_skips_peer_authored_pending_documents() {
        let test = test_pipeline().await;
        let document_id =
            write_peer_import(&test.storage, test.namespace, "text.pdf", TEXT_PDF).await;

        test.pipeline
            .resume_collection(test.namespace, &test.index)
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;

        assert_eq!(
            test.head(&document_id).await.result,
            ResultState::Pending,
            "a peer's pending document is not extracted here"
        );
        assert!(test
            .pipeline
            .get_progress(&test.namespace.to_string())
            .await
            .is_none());
    }

    /// An index record whose revision differs from the published result is
    /// reconciled, and one whose document is gone is evicted, without any
    /// extraction.
    #[tokio::test(flavor = "multi_thread")]
    async fn resume_reconciles_stale_and_orphaned_index_records() {
        let test = test_pipeline().await;
        let path = test.path("text.pdf", TEXT_PDF);
        let report = test.pipeline.import_files(test.namespace, vec![path]).await;
        let document_id = report.imported[0].document_id.clone();
        test.wait_for_result(&document_id).await;
        test.wait_for_search("digital", 1).await;

        let collection_id = test.namespace.to_string();
        let external_id = document_external_id(&collection_id, &document_id);

        // A stale revision stands in for an index written from older evidence.
        test.index_worker
            .index_documents(vec![crate::search::DocumentToIndex {
                id: external_id.clone(),
                document_id: document_id.clone(),
                document_name: "text.pdf".to_string(),
                content: "stale text".to_string(),
                result_revision: "stale-revision".to_string(),
                collection_id: collection_id.clone(),
            }])
            .await
            .unwrap();
        assert_eq!(test.search("stale"), 1);

        let orphan_id = "vanished-document";
        test.index_worker
            .index_documents(vec![crate::search::DocumentToIndex {
                id: document_external_id(&collection_id, orphan_id),
                document_id: orphan_id.to_string(),
                document_name: "vanished.pdf".to_string(),
                content: "vanished text".to_string(),
                result_revision: "orphan-revision".to_string(),
                collection_id: collection_id.clone(),
            }])
            .await
            .unwrap();

        test.pipeline
            .resume_collection(test.namespace, &test.index)
            .await
            .unwrap();

        test.wait_for_search("stale", 0).await;
        test.wait_for_search("digital", 1).await;
        let deadline = Instant::now() + Duration::from_secs(60);
        while get_indexed_document_by_external_id(
            &test.index,
            &document_external_id(&collection_id, orphan_id),
        )
        .unwrap()
        .is_some()
        {
            assert!(
                Instant::now() < deadline,
                "an orphaned index record is evicted"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(indexed_document_ids(&test.index, &collection_id)
            .unwrap()
            .contains(&document_id));
    }

    /// Restoring a document exposes its evidence again without extracting
    /// anything, and trashing hides it from search.
    #[tokio::test(flavor = "multi_thread")]
    async fn trash_and_restore_never_extract() {
        let test = test_pipeline().await;
        let path = test.path("text.pdf", TEXT_PDF);
        let report = test.pipeline.import_files(test.namespace, vec![path]).await;
        let document_id = report.imported[0].document_id.clone();
        let before = test.wait_for_result(&document_id).await;
        test.wait_for_search("digital", 1).await;

        test.pipeline
            .trash_document(test.namespace, &document_id)
            .await
            .unwrap();
        test.wait_for_search("digital", 0).await;

        test.pipeline
            .restore_document(test.namespace, &document_id)
            .await
            .unwrap();
        test.wait_for_search("digital", 1).await;
        assert_eq!(
            test.head(&document_id).await.result,
            before,
            "restore exposes the same result"
        );
    }

    /// Retrying is explicit: it replaces a recorded failure, and a document
    /// without local bytes is not queued.
    #[tokio::test(flavor = "multi_thread")]
    async fn retry_replaces_a_failed_result() {
        let test = test_pipeline().await;
        let path = test.path("broken.pdf", b"not a document");
        let report = test.pipeline.import_files(test.namespace, vec![path]).await;
        let document_id = report.imported[0].document_id.clone();
        assert!(matches!(
            test.wait_for_result(&document_id).await,
            ResultState::Failed { .. }
        ));

        test.pipeline
            .retry_extraction(test.namespace, &document_id)
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(
            matches!(
                test.head(&document_id).await.result,
                ResultState::Failed { .. }
            ),
            "the retry ran and recorded the same verdict"
        );

        let err = test
            .pipeline
            .process_pending(test.namespace, &document_id)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("no pending extraction"));
    }

    /// A blank document is indexed by its filename even though it has no text.
    #[tokio::test(flavor = "multi_thread")]
    async fn blank_document_is_searchable_by_name() {
        let test = test_pipeline().await;
        let path = test.path("blank.pdf", BLANK_PDF);
        let report = test.pipeline.import_files(test.namespace, vec![path]).await;
        let document_id = report.imported[0].document_id.clone();
        assert!(matches!(
            test.wait_for_result(&document_id).await,
            ResultState::Ready { .. }
        ));
        test.wait_for_search("blank", 1).await;
        assert_eq!(test.search("document"), 0, "no text was invented");
    }

    /// Committing an extraction for a document that no longer has membership
    /// writes nothing.
    #[tokio::test]
    async fn commit_without_membership_is_a_no_op() {
        let test = test_pipeline().await;
        let outcome = test
            .storage
            .read()
            .await
            .commit_failure(
                test.namespace,
                "missing-document",
                crate::extraction::FailureKind::Corrupt,
                "nope",
            )
            .await
            .unwrap();
        assert_eq!(outcome, CommitOutcome::NoDocument);
    }

    /// Stopping the pipeline joins everything it started, and the work it did
    /// not finish is re-derived by the next pipeline over the same storage —
    /// there is no job state to lose and no task left behind to fight it.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_stopped_pipeline_is_joined_and_a_restart_finishes_the_work() {
        let test = test_pipeline().await;
        let path = test.path("text.pdf", TEXT_PDF);

        // Membership without extraction, as an import interrupted before its
        // worker ran leaves it.
        let outcome = test
            .storage
            .read()
            .await
            .import_original(test.namespace, &path)
            .await
            .unwrap();
        let document_id = outcome.document.id.clone();
        assert_eq!(
            test.head(&document_id).await.result,
            ResultState::Pending,
            "nothing has been extracted yet"
        );

        test.pipeline.shutdown_and_join().await.unwrap();
        test.pipeline.shutdown_and_join().await.unwrap();
        assert_eq!(
            test.head(&document_id).await.result,
            ResultState::Pending,
            "a stopped pipeline publishes nothing"
        );

        // Opening the app again over the same storage and index picks the work
        // up from the collection's records.
        let (restarted, _events) = Pipeline::new(test.storage.clone(), test.index_worker.clone());
        restarted
            .resume_collection(test.namespace, &test.index)
            .await
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(120);
        loop {
            if matches!(
                test.head(&document_id).await.result,
                ResultState::Ready { .. }
            ) {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "the restarted pipeline never finished the interrupted extraction"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        restarted.shutdown_and_join().await.unwrap();
        drop(restarted);
        drop(test);
    }
}
