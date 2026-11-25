//! Event-driven document processing pipeline.
//!
//! # Architecture
//!
//! Local imports hand off explicitly between stages:
//!
//! ```text
//! import_files()
//!       │ store source bytes (format from the path's extension)
//!       ▼
//!   Extract worker ──register resources, commit extraction──► Index worker
//!       │                                                      │
//!       │ linked resource with a parser                        ▼
//!       └──────────────► Extract worker             project latest extraction
//!                                                       → milli index
//! ```
//!
//! One extract job means "ensure this blob has an extraction". A blob is a
//! document source or a resource emitted by a parser; both use the same
//! `files/{blob_id}/` layout and the same job kind. Resources are stored before
//! the extraction that links them is published. A linked resource whose MIME
//! type has no parser is stored but not queued; it is not an extraction
//! failure.
//!
//! Remote metadata, state, and extraction changes trigger index reconciliation.
//! Local mutations hand off their work explicitly.

mod extract_queue;
mod index_queue;
mod progress;
mod types;
mod watcher;
mod workers;

pub use index_queue::IndexQueue;
pub use progress::{PipelineProgress, ProgressTracker, StageProgress};
pub use types::{ExtractJob, IndexJob, Stage};
pub use watcher::{CollectionWatcher, JobSenders};

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use futures::StreamExt;
use iroh::Watcher;
use iroh_docs::NamespaceId;
use tokio::sync::{mpsc, RwLock};
use tokio_util::sync::CancellationToken;

use crate::search::{indexed_extraction_hashes, IndexWorkerHandle};
use crate::storage::{DocumentMetadata, Storage};

use extract_queue::ExtractQueue;
use workers::spawn_extract_workers;

/// Number of workers per stage.
const EXTRACT_WORKERS: usize = 4;

/// Events the pipeline surfaces to the application layer.
///
/// Progress is display state; invalidation says only *that* a peer changed a
/// collection's entries, never what they now contain — listeners re-read storage.
#[derive(Debug, Clone)]
pub enum AppEvent {
    /// Pipeline progress changed for a collection.
    Progress(PipelineProgress),
    /// A peer changed entries in a collection; readers of its document listing must re-read.
    CollectionInvalidated { namespace: NamespaceId },
    /// Live sharing state changed: one collection's when `namespace` is set,
    /// otherwise the device's network reachability.
    SharingStatusChanged { namespace: Option<NamespaceId> },
}

/// Event-driven document processing pipeline.
///
/// Coordinates workers and watchers for document processing.
/// Each collection gets a watcher that dispatches to shared worker pools.
pub struct Pipeline {
    storage: Arc<RwLock<Storage>>,

    // Parser backends extraction dispatches to by stored MIME type
    registry: Arc<crate::parsers::Registry>,

    // Coalescing extract queue shared by every producer and the extract workers
    extract_queue: ExtractQueue,

    // Coalescing queue shared by every index producer and the index worker
    index_queue: IndexQueue,

    // Per-collection watchers
    watchers: Arc<RwLock<HashMap<NamespaceId, CollectionWatcher>>>,

    // Shared progress tracker
    progress: ProgressTracker,

    // Master cancellation token
    cancel: CancellationToken,

    // Application-layer event sink (progress + invalidation)
    events: mpsc::UnboundedSender<AppEvent>,
}

impl Pipeline {
    /// Create a new pipeline.
    ///
    /// Spawns worker pools for extract and index stages.
    /// Returns the pipeline and the receiver for application-layer events.
    pub fn new(
        storage: Arc<RwLock<Storage>>,
        index_worker: IndexWorkerHandle,
    ) -> (Self, mpsc::UnboundedReceiver<AppEvent>) {
        let (events, events_rx) = mpsc::unbounded_channel();
        let progress = ProgressTracker::new(events.clone());
        let cancel = CancellationToken::new();

        let extract_queue = ExtractQueue::new(progress.clone());
        let index_queue = IndexQueue::new(progress.clone());

        let registry = Arc::new(crate::parsers::default_registry());

        // Relay reachability is display state mirrored by the sharing read
        // model; this task only signals that it changed.
        spawn_relay_watcher(storage.clone(), events.clone(), cancel.child_token());

        // Spawn worker pools
        spawn_extract_workers(
            EXTRACT_WORKERS,
            extract_queue.clone(),
            registry.clone(),
            storage.clone(),
            index_queue.clone(),
            progress.clone(),
            cancel.child_token(),
        );

        workers::spawn_index_worker(
            index_queue.clone(),
            storage.clone(),
            index_worker,
            progress.clone(),
            cancel.child_token(),
        );

        tracing::info!(extract_workers = EXTRACT_WORKERS, "Pipeline started");

        (
            Self {
                storage,
                registry,
                extract_queue,
                index_queue,
                watchers: Arc::new(RwLock::new(HashMap::new())),
                progress,
                cancel,
                events,
            },
            events_rx,
        )
    }

    /// Start watching a collection for events.
    ///
    /// Subscribes to iroh-docs events and dispatches them to workers. Returns
    /// once the subscription is active, so a caller may start sync afterwards
    /// without missing events.
    pub async fn watch(&self, namespace_id: NamespaceId) -> anyhow::Result<()> {
        let mut watchers = self.watchers.write().await;

        if watchers.contains_key(&namespace_id) {
            tracing::debug!(namespace = %namespace_id, "Already watching");
            return Ok(());
        }

        let sharing = self.storage.read().await.sharing().clone();
        let senders = JobSenders {
            index: self.index_queue.clone(),
            events: self.events.clone(),
            sharing,
        };

        let watcher = CollectionWatcher::spawn(
            namespace_id,
            self.storage.clone(),
            senders,
            self.cancel.child_token(),
        )
        .await?;

        watchers.insert(namespace_id, watcher);
        tracing::info!(namespace = %namespace_id, "Started watching collection");
        Ok(())
    }

    /// Stop watching a collection and wait for its watcher to finish.
    ///
    /// Removing an absent watcher is a no-op.
    pub async fn unwatch(&self, namespace_id: &NamespaceId) -> anyhow::Result<()> {
        let watcher = self.watchers.write().await.remove(namespace_id);
        if let Some(watcher) = watcher {
            watcher.shutdown().await?;
            tracing::info!(namespace = %namespace_id, "Stopped watching collection");
        }
        Ok(())
    }

    /// Import files into a collection.
    ///
    /// Stores each file's source bytes and queues extraction for every
    /// document it stored, returning the metadata. The extract worker registers
    /// any emitted resources and hands a successful extraction to the index
    /// worker.
    pub async fn import_files(
        &self,
        namespace_id: NamespaceId,
        paths: Vec<PathBuf>,
    ) -> (Vec<DocumentMetadata>, Vec<(PathBuf, String)>) {
        let collection_id = namespace_id.to_string();
        let mut documents = Vec::new();
        let mut errors = Vec::new();

        for path in paths {
            // Store runs inline rather than through a worker channel, but
            // still accounts for its job through the same transitions.
            self.progress.enqueue(&collection_id, Stage::Store).await;
            self.progress.start(&collection_id, Stage::Store).await;

            // An unsupported path fails the store stage like any other
            // store error; the UI reports it per file.
            let result = match self.registry.format_for_path(&path) {
                Ok(format) => {
                    let storage = self.storage.read().await;
                    storage.store_source(&path, namespace_id, format.mime).await
                }
                Err(e) => Err(e),
            };

            match result {
                Ok(metadata) => {
                    tracing::info!(blob_id = %metadata.id, path = %path.display(), "Stored source");
                    // Queue the next stage before settling this one so progress
                    // never reports every stage idle between the handoff.
                    self.extract_queue
                        .enqueue(namespace_id, metadata.id.clone())
                        .await;
                    self.progress.finish_ok(&collection_id, Stage::Store).await;
                    documents.push(metadata);
                }
                Err(e) => {
                    tracing::error!(path = %path.display(), error = %e, "Failed to store source");
                    self.progress.finish_err(&collection_id, Stage::Store).await;
                    errors.push((path, e.to_string()));
                }
            }
        }

        (documents, errors)
    }

    /// Queue catch-up work for a collection after startup.
    ///
    /// Storage's pending list yields local active documents and registered
    /// resources that have no extraction; all are queued for extraction. Its
    /// active-document extraction heads and the index's revisions are diffed in
    /// both directions: missing or stale records are queued for reconciliation,
    /// and index records with no active extraction head are evicted.
    ///
    /// Returns after enqueueing the work; the workers run it asynchronously.
    pub async fn resume_collection(
        &self,
        namespace_id: NamespaceId,
        index: &milli::Index,
    ) -> anyhow::Result<()> {
        let collection_id = namespace_id.to_string();

        let (heads, pending) = {
            let storage = self.storage.read().await;
            let heads = storage.document_extraction_heads(namespace_id).await?;
            let pending = storage.pending_extractions(namespace_id).await?;
            (heads, pending)
        };

        for (blob_id, mime) in pending {
            if self.registry.parser_for(&mime).is_ok() {
                self.extract_queue.enqueue(namespace_id, blob_id).await;
            }
        }

        let indexed = indexed_extraction_hashes(index, &collection_id)?;

        for (document_id, latest_hash) in &heads {
            if indexed.get(document_id) != Some(latest_hash) {
                self.index_queue
                    .enqueue(namespace_id, document_id.clone())
                    .await;
            }
        }

        for document_id in indexed.keys().filter(|id| !heads.contains_key(*id)) {
            self.index_queue
                .enqueue(namespace_id, document_id.clone())
                .await;
        }

        Ok(())
    }

    /// Queue index reconciliation for one document.
    ///
    /// Producers that change a document's indexable state outside the watcher
    /// (local delete and undelete) use this: the index worker re-reads storage
    /// and evicts records for absent or deleted documents, or reindexes the
    /// latest extraction.
    pub async fn request_index(&self, namespace_id: NamespaceId, doc_id: String) {
        self.index_queue.enqueue(namespace_id, doc_id).await;
    }

    /// Get progress for a collection.
    pub async fn get_progress(&self, collection_id: &str) -> Option<PipelineProgress> {
        self.progress.get(collection_id).await
    }

    /// Get progress for all active collections.
    pub async fn get_all_progress(&self) -> Vec<PipelineProgress> {
        self.progress.get_all_active().await
    }

    /// Get the progress tracker for external use.
    pub fn progress_tracker(&self) -> &ProgressTracker {
        &self.progress
    }

    /// Shutdown the pipeline.
    pub fn shutdown(&self) {
        self.cancel.cancel();
        tracing::info!("Pipeline shutdown requested");
    }
}

impl Drop for Pipeline {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

/// Emit a device-level sharing status change whenever home relay state changes.
fn spawn_relay_watcher(
    storage: Arc<RwLock<Storage>>,
    events: mpsc::UnboundedSender<AppEvent>,
    cancel: CancellationToken,
) {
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
    });
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::time::Duration;

    use milli::update::IndexerConfig;
    use tokio::sync::mpsc;

    use super::*;
    use crate::search::{
        document_external_id, get_indexed_document, get_indexed_document_by_external_id,
        indexed_document_ids, search_index, DocumentToIndex, SearchParams,
    };
    use crate::storage::{doc_meta_key, doc_source_key, doc_state_key, DocumentState};
    use crate::text::{Extraction, ParserId, SourceLocation, Unit};

    /// One-page PDF with a standard Helvetica text run.
    const TEXT_PDF: &[u8] = include_bytes!("../../tests/fixtures/text.pdf");

    /// A real pipeline over temporary storage and a temporary search index.
    struct TestPipeline {
        _temp: tempfile::TempDir,
        storage: Arc<RwLock<Storage>>,
        index: Arc<milli::Index>,
        index_worker: IndexWorkerHandle,
        pipeline: Pipeline,
        _events: mpsc::UnboundedReceiver<AppEvent>,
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

        TestPipeline {
            _temp: temp,
            storage,
            index,
            index_worker,
            pipeline,
            _events: events,
        }
    }

    fn extraction(markdown: &str) -> Extraction {
        Extraction {
            parser: ParserId {
                name: "test".to_string(),
            },
            markdown: markdown.to_string(),
            units: vec![Unit {
                location: SourceLocation::Page(1),
                spans: std::iter::once(0..markdown.len()).collect(),
            }],
            resources: BTreeSet::new(),
        }
    }

    /// Wait until the collection has no active work and the named stages have
    /// completed at least `extract` and `index` jobs.
    async fn wait_idle(
        pipeline: &Pipeline,
        namespace_id: NamespaceId,
        extract: usize,
        index: usize,
    ) {
        let collection_id = namespace_id.to_string();
        tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                let progress = pipeline
                    .get_progress(&collection_id)
                    .await
                    .expect("collection progress");
                assert_eq!(progress.extract.failed, 0);
                assert_eq!(progress.index.failed, 0);
                if progress.extract.completed >= extract
                    && progress.index.completed >= index
                    && !progress.is_active()
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("pipeline did not settle");
    }

    /// A local import runs Store → Extract → Index exactly once per document
    /// and the document becomes searchable by its extracted text.
    #[tokio::test]
    async fn import_stores_extracts_indexes_and_becomes_searchable() {
        let temp_dir = tempfile::tempdir().unwrap();
        let storage = Arc::new(RwLock::new(
            Storage::open(&temp_dir.path().join("iroh")).await.unwrap(),
        ));
        let index = Arc::new(crate::search::open_index(&temp_dir.path().join("search")).unwrap());
        let index_worker =
            crate::search::spawn_index_worker(index.clone(), IndexerConfig::default());
        let (namespace_id, _) = storage
            .read()
            .await
            .create_collection("Import Test")
            .await
            .unwrap();

        let (pipeline, _events) = Pipeline::new(storage.clone(), index_worker);
        pipeline.watch(namespace_id).await.unwrap();

        let pdf_path = temp_dir.path().join("text.pdf");
        tokio::fs::write(&pdf_path, TEXT_PDF).await.unwrap();
        let (documents, errors) = pipeline.import_files(namespace_id, vec![pdf_path]).await;
        assert!(errors.is_empty(), "import failed: {errors:?}");
        assert_eq!(documents.len(), 1);
        let doc_id = documents[0].id.clone();

        wait_idle(&pipeline, namespace_id, 1, 1).await;

        let collection_id = namespace_id.to_string();
        let results = search_index(
            &index,
            SearchParams {
                query: "digital",
                limit: 10,
                offset: 0,
                collection_id: &collection_id,
            },
        )
        .unwrap();
        assert_eq!(results.hits.len(), 1, "imported document is not searchable");
        let rtxn = index.read_txn().unwrap();
        let document = get_indexed_document(&index, &rtxn, results.hits[0].doc_id)
            .unwrap()
            .expect("hit must deserialize as an indexed document");
        assert_eq!(document.document_id, doc_id);

        pipeline.shutdown();
    }

    /// A locally authored document with no extraction is extracted and indexed
    /// by the startup resume pass.
    #[tokio::test]
    async fn resume_extracts_and_indexes_local_document_without_extraction() {
        let test = test_pipeline().await;
        let (namespace_id, _) = test
            .storage
            .read()
            .await
            .create_collection("Resume Local")
            .await
            .unwrap();
        let document = test
            .storage
            .read()
            .await
            .add_document(namespace_id, "text.pdf", "application/pdf", TEXT_PDF)
            .await
            .unwrap();

        test.pipeline
            .resume_collection(namespace_id, &test.index)
            .await
            .unwrap();

        wait_idle(&test.pipeline, namespace_id, 1, 1).await;

        let extraction = test
            .storage
            .read()
            .await
            .document_extraction(namespace_id, &document.id)
            .await
            .unwrap();
        assert!(
            extraction.is_some(),
            "resume did not extract the local document"
        );

        let collection_id = namespace_id.to_string();
        let results = search_index(
            &test.index,
            SearchParams {
                query: "digital",
                limit: 10,
                offset: 0,
                collection_id: &collection_id,
            },
        )
        .unwrap();
        assert_eq!(results.hits.len(), 1, "resumed document is not searchable");
        let rtxn = test.index.read_txn().unwrap();
        let indexed = get_indexed_document(&test.index, &rtxn, results.hits[0].doc_id)
            .unwrap()
            .expect("hit must deserialize as an indexed document");
        assert_eq!(indexed.document_id, document.id);

        test.pipeline.shutdown();
    }

    /// A registered resource with a supported MIME type is extracted through
    /// the pending list but is not treated as a top-level document to index.
    #[tokio::test]
    async fn resume_extracts_registered_child_without_indexing_it() {
        let test = test_pipeline().await;
        let (namespace_id, _) = test
            .storage
            .read()
            .await
            .create_collection("Resume Child")
            .await
            .unwrap();
        let hash = test
            .storage
            .read()
            .await
            .store_resource(
                namespace_id,
                b"This is a test document with enough characters to count as digital",
                "text/plain",
            )
            .await
            .unwrap();
        let child = hash.to_hex();

        test.pipeline
            .resume_collection(namespace_id, &test.index)
            .await
            .unwrap();

        wait_idle(&test.pipeline, namespace_id, 1, 0).await;

        let extraction = test
            .storage
            .read()
            .await
            .latest_extraction(namespace_id, &child)
            .await
            .unwrap();
        assert!(
            extraction.is_some(),
            "resume did not extract the registered child"
        );
        assert!(
            indexed_document_ids(&test.index, &namespace_id.to_string())
                .unwrap()
                .is_empty(),
            "a linked child was indexed as a document"
        );

        test.pipeline.shutdown();
    }

    /// A source written by a peer is not extracted locally, even though it has
    /// no extraction yet.
    #[tokio::test]
    async fn resume_skips_peer_authored_source_without_extraction() {
        let test = test_pipeline().await;
        let (namespace_id, peer, document_id) = {
            let storage = test.storage.read().await;
            let doc = storage.docs().create().await.unwrap();
            let namespace_id = doc.id();
            let peer = storage.docs().author_create().await.unwrap();
            let source_hash = storage.store_blob(TEXT_PDF).await.unwrap();
            let document_id = source_hash.to_hex();
            let metadata = DocumentMetadata {
                id: document_id.clone(),
                name: "peer.pdf".to_string(),
                file_type: "application/pdf".to_string(),
                tags: Vec::new(),
                created_at: "test".to_string(),
            };
            let meta_bytes = serde_json::to_vec(&metadata).unwrap();
            let meta_hash = storage.store_blob(&meta_bytes).await.unwrap();
            doc.set_hash(
                peer,
                doc_meta_key(&document_id).into_bytes(),
                meta_hash,
                meta_bytes.len() as u64,
            )
            .await
            .unwrap();
            doc.set_hash(
                peer,
                doc_source_key(&document_id).into_bytes(),
                source_hash,
                TEXT_PDF.len() as u64,
            )
            .await
            .unwrap();
            let state_bytes = serde_json::to_vec(&DocumentState::Active).unwrap();
            let state_hash = storage.store_blob(&state_bytes).await.unwrap();
            doc.set_hash(
                peer,
                doc_state_key(&document_id).into_bytes(),
                state_hash,
                state_bytes.len() as u64,
            )
            .await
            .unwrap();
            doc.close().await.unwrap();
            (namespace_id, peer, document_id)
        };

        assert_eq!(
            test.storage
                .read()
                .await
                .source_author(namespace_id, &document_id)
                .await
                .unwrap(),
            Some(peer)
        );

        test.pipeline
            .resume_collection(namespace_id, &test.index)
            .await
            .unwrap();

        tokio::time::sleep(Duration::from_millis(300)).await;
        let extraction = test
            .storage
            .read()
            .await
            .latest_extraction(namespace_id, &document_id)
            .await
            .unwrap();
        assert!(
            extraction.is_none(),
            "peer-authored source was extracted locally"
        );
        assert!(
            test.pipeline
                .get_progress(&namespace_id.to_string())
                .await
                .is_none(),
            "peer-authored source was queued for extraction"
        );

        test.pipeline.shutdown();
    }

    /// A latest extraction with no index record in its own collection is
    /// queued for indexing, even when the same document ID is indexed
    /// elsewhere.
    #[tokio::test]
    async fn resume_indexes_extraction_missing_from_its_collection() {
        let test = test_pipeline().await;
        let (namespace_id, _) = test
            .storage
            .read()
            .await
            .create_collection("Resume Extraction")
            .await
            .unwrap();
        let document = test
            .storage
            .read()
            .await
            .add_document(
                namespace_id,
                "report.pdf",
                "application/pdf",
                b"canonical source",
            )
            .await
            .unwrap();

        {
            let storage = test.storage.read().await;
            storage
                .write_extraction(
                    namespace_id,
                    &document.id,
                    &extraction("resume marker text"),
                )
                .await
                .unwrap();
        }

        let other_collection = "other-collection";
        let other_document = DocumentToIndex {
            id: document_external_id(other_collection, &document.id),
            document_id: document.id.clone(),
            document_name: "report.pdf".to_string(),
            content: "other collection text".to_string(),
            extraction_hash: "other-hash".to_string(),
            collection_id: other_collection.to_string(),
        };
        test.index_worker
            .index_documents(vec![other_document])
            .await
            .unwrap();

        test.pipeline
            .resume_collection(namespace_id, &test.index)
            .await
            .unwrap();

        let collection_id = namespace_id.to_string();
        wait_idle(&test.pipeline, namespace_id, 0, 1).await;

        let indexed = indexed_document_ids(&test.index, &collection_id).unwrap();
        assert!(indexed.contains(&document.id));
        assert!(
            indexed_document_ids(&test.index, other_collection)
                .unwrap()
                .contains(&document.id),
            "the other collection's index record was changed"
        );

        let results = search_index(
            &test.index,
            SearchParams {
                query: "marker",
                limit: 10,
                offset: 0,
                collection_id: &collection_id,
            },
        )
        .unwrap();
        assert_eq!(results.hits.len(), 1, "extraction was not indexed");

        test.pipeline.shutdown();
    }

    /// An index record whose revision differs from the latest extraction is
    /// reconciled by the startup resume pass.
    #[tokio::test]
    async fn resume_reindexes_stale_index_revision() {
        let test = test_pipeline().await;
        let (namespace_id, _) = test
            .storage
            .read()
            .await
            .create_collection("Resume Revision")
            .await
            .unwrap();
        let collection_id = namespace_id.to_string();
        let document = test
            .storage
            .read()
            .await
            .add_document(
                namespace_id,
                "report.pdf",
                "application/pdf",
                b"revision source",
            )
            .await
            .unwrap();
        let latest = {
            let storage = test.storage.read().await;
            let latest = extraction("fresh revision marker");
            storage
                .write_extraction(namespace_id, &document.id, &latest)
                .await
                .unwrap();
            latest
        };
        let latest_hash = test
            .storage
            .read()
            .await
            .latest_extraction(namespace_id, &document.id)
            .await
            .unwrap()
            .unwrap()
            .hash
            .to_hex();

        let external_id = document_external_id(&collection_id, &document.id);
        test.index_worker
            .index_documents(vec![DocumentToIndex {
                id: external_id.clone(),
                document_id: document.id.clone(),
                document_name: "report.pdf".to_string(),
                content: "stale revision marker".to_string(),
                extraction_hash: "stale-hash".to_string(),
                collection_id: collection_id.clone(),
            }])
            .await
            .unwrap();

        test.pipeline
            .resume_collection(namespace_id, &test.index)
            .await
            .unwrap();

        wait_idle(&test.pipeline, namespace_id, 0, 1).await;

        let indexed = get_indexed_document_by_external_id(&test.index, &external_id)
            .unwrap()
            .expect("document index record");
        assert_eq!(indexed.extraction_hash, latest_hash);
        assert_eq!(indexed.content, latest.project_text().text());

        test.pipeline.shutdown();
    }

    /// Index records whose document no longer exists in storage are
    /// reconciled away by the startup resume pass.
    #[tokio::test]
    async fn resume_evicts_records_for_documents_absent_from_storage() {
        let test = test_pipeline().await;
        let (namespace_id, _) = test
            .storage
            .read()
            .await
            .create_collection("Resume Evict")
            .await
            .unwrap();
        let collection_id = namespace_id.to_string();
        let ghost_id = "vanished-document";
        let external_id = document_external_id(&collection_id, ghost_id);
        test.index_worker
            .index_documents(vec![DocumentToIndex {
                id: external_id.clone(),
                document_id: ghost_id.to_string(),
                document_name: "vanished.pdf".to_string(),
                content: "vanished document text".to_string(),
                extraction_hash: "vanished-hash".to_string(),
                collection_id: collection_id.clone(),
            }])
            .await
            .unwrap();
        assert!(
            get_indexed_document_by_external_id(&test.index, &external_id)
                .unwrap()
                .is_some()
        );

        test.pipeline
            .resume_collection(namespace_id, &test.index)
            .await
            .unwrap();

        wait_idle(&test.pipeline, namespace_id, 0, 1).await;

        assert!(
            get_indexed_document_by_external_id(&test.index, &external_id)
                .unwrap()
                .is_none(),
            "the index record for a vanished document was not evicted"
        );

        test.pipeline.shutdown();
    }

    /// Queue one reconciliation and wait until the index stage settles with
    /// at least `completed` finished jobs.
    async fn reconcile_and_wait(
        test: &TestPipeline,
        namespace_id: NamespaceId,
        doc_id: &str,
        completed: usize,
    ) {
        test.pipeline
            .request_index(namespace_id, doc_id.to_string())
            .await;
        let collection_id = namespace_id.to_string();
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                let progress = test
                    .pipeline
                    .get_progress(&collection_id)
                    .await
                    .expect("collection progress");
                assert_eq!(progress.index.failed, 0);
                if progress.index.completed >= completed && !progress.is_active() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("requested reconciliation did not settle");
    }

    /// A requested reconciliation evicts the index record of a deleted
    /// document and indexes it again once the document is restored.
    #[tokio::test]
    async fn request_index_reconciles_a_reversible_deletion() {
        let test = test_pipeline().await;
        let (namespace_id, _) = test
            .storage
            .read()
            .await
            .create_collection("Reconcile Delete")
            .await
            .unwrap();
        let collection_id = namespace_id.to_string();
        let document = test
            .storage
            .read()
            .await
            .add_document(
                namespace_id,
                "report.pdf",
                "application/pdf",
                b"reconcile source",
            )
            .await
            .unwrap();
        {
            let storage = test.storage.read().await;
            storage
                .write_extraction(
                    namespace_id,
                    &document.id,
                    &extraction("reconcile marker text"),
                )
                .await
                .unwrap();
        }

        reconcile_and_wait(&test, namespace_id, &document.id, 1).await;
        assert!(
            indexed_document_ids(&test.index, &collection_id)
                .unwrap()
                .contains(&document.id),
            "document's extraction was not indexed"
        );

        test.storage
            .read()
            .await
            .delete_document(namespace_id, &document.id)
            .await
            .unwrap();
        reconcile_and_wait(&test, namespace_id, &document.id, 2).await;
        assert!(
            !indexed_document_ids(&test.index, &collection_id)
                .unwrap()
                .contains(&document.id),
            "deleted document's index record was not evicted"
        );

        test.storage
            .read()
            .await
            .undelete_document(namespace_id, &document.id)
            .await
            .unwrap();
        reconcile_and_wait(&test, namespace_id, &document.id, 3).await;
        assert!(
            indexed_document_ids(&test.index, &collection_id)
                .unwrap()
                .contains(&document.id),
            "restored document's extraction was not indexed"
        );

        test.pipeline.shutdown();
    }
}
