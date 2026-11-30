//! Worker pools for pipeline stages.

use std::sync::Arc;

use anyhow::Context;
use tokio::sync::{mpsc, Mutex, RwLock};
use tokio_util::sync::CancellationToken;

use crate::parsers::{ParsedExtraction, Registry};
use crate::search::{document_external_id, DocumentToIndex, IndexWorkerHandle};
use crate::storage::{CommitOutcome, Storage};

use super::extract_queue::ExtractQueue;
use super::index_queue::IndexQueue;
use super::progress::ProgressTracker;
use super::types::Stage;

/// Shared receiver for multiple workers pulling from one unbounded channel.
pub struct SharedReceiver<T> {
    rx: Arc<Mutex<mpsc::UnboundedReceiver<T>>>,
}

impl<T> SharedReceiver<T> {
    pub fn new_unbounded(rx: mpsc::UnboundedReceiver<T>) -> Self {
        Self {
            rx: Arc::new(Mutex::new(rx)),
        }
    }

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

/// Spawn extract workers.
///
/// A job means "ensure this source has an extraction". The parser is chosen
/// from the MIME type registered for the source, never from a local file name.
/// Linked sources a parser emits are registered before the extraction that
/// links them is published; extractable linked sources are queued as normal
/// jobs on this same pool. A linked source that no parser handles is stored but
/// not queued, so an image is not an extraction failure.
pub fn spawn_extract_workers(
    count: usize,
    queue: ExtractQueue,
    registry: Arc<Registry>,
    storage: Arc<RwLock<Storage>>,
    index_queue: IndexQueue,
    progress: ProgressTracker,
    cancel: CancellationToken,
) {
    for i in 0..count {
        let queue = queue.clone();
        let registry = registry.clone();
        let storage = storage.clone();
        let index_queue = index_queue.clone();
        let progress = progress.clone();
        let cancel = cancel.clone();

        tokio::spawn(async move {
            tracing::debug!(worker = i, "Extract worker started");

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

                match extract_source(
                    &registry,
                    &storage,
                    &queue,
                    &index_queue,
                    job.namespace_id,
                    &job.source_id,
                )
                .await
                {
                    Ok(()) => {
                        tracing::debug!(source_id = %job.source_id, "Extract job finished");
                        progress.finish_ok(&collection_id, Stage::Extract).await;
                    }
                    Err(e) => {
                        tracing::error!(source_id = %job.source_id, error = %e, "Extract failed");
                        progress.finish_err(&collection_id, Stage::Extract).await;
                    }
                }

                queue.finish(&job).await;
            }

            tracing::debug!(worker = i, "Extract worker stopped");
        });
    }
}

/// Spawn index worker.
///
/// Single worker that reconciles an active root's index record in milli with
/// its latest extraction. A root that is gone, deleted, or has no extraction
/// loses its stale record. A linked source with no active root reconciles to
/// the same no-op.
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

            let result = reconcile_root(
                &storage,
                &index_worker,
                job.namespace_id,
                &collection_id,
                &job.root_id,
            )
            .await;

            match result {
                Ok(()) => {
                    tracing::debug!(root_id = %job.root_id, "Root reconciled");
                    progress.finish_ok(&collection_id, Stage::Index).await;
                }
                Err(e) => {
                    tracing::error!(root_id = %job.root_id, error = %e, "Index failed");
                    progress.finish_err(&collection_id, Stage::Index).await;
                }
            }
        }

        tracing::debug!("Index worker stopped");
    });
}

/// Extract one source and publish the result.
///
/// The registered linked sources are stored before the extraction entry that
/// links them. Linked sources a parser handles are queued for extraction, and
/// only an active root queues index reconciliation. Every path, including a
/// deleted source or an unsupported linked MIME, is a terminal success; the
/// caller owns progress accounting.
async fn extract_source(
    registry: &Arc<Registry>,
    storage: &RwLock<Storage>,
    extract_queue: &ExtractQueue,
    index_queue: &IndexQueue,
    namespace_id: iroh_docs::NamespaceId,
    source_id: &str,
) -> anyhow::Result<()> {
    let input = {
        let storage_guard = storage.read().await;
        storage_guard
            .extraction_input(namespace_id, source_id)
            .await?
    };
    let Some((mime, source)) = input else {
        // A source that was extracted by another producer while this job waited
        // still needs its new membership reconciled.
        reconcile_extracted_root(storage, index_queue, namespace_id, source_id).await?;
        return Ok(());
    };

    if registry.parser_for(&mime).is_err() {
        tracing::debug!(
            source_id = %source_id,
            mime = %mime,
            "No parser handles this linked source; stored without extraction"
        );
        return Ok(());
    }

    // The registry moves into the blocking task so the parser is resolved
    // there, alongside the extraction it belongs to.
    let registry_for_extract = registry.clone();
    let parsed = tokio::task::spawn_blocking(move || {
        let (parser, format) = registry_for_extract.parser_for(&mime)?;
        parser.extract(format, &source)
    })
    .await
    .context("Extract task panicked")??;

    let (extraction, sources) = parsed.into_parts();

    let storage_guard = storage.read().await;

    let mut linked = Vec::new();
    for linked_source in sources {
        let extractable = registry.parser_for(linked_source.mime).is_ok();
        let hash = storage_guard
            .register_link(namespace_id, &linked_source.bytes, linked_source.mime)
            .await?;
        if extractable {
            linked.push(hash);
        }
    }

    match storage_guard
        .commit_extraction(namespace_id, source_id, &extraction)
        .await?
    {
        CommitOutcome::Written => {}
        CommitOutcome::SourceGone => {
            tracing::debug!(source_id = %source_id, "Source deleted during extract");
            return Ok(());
        }
    }

    let top_level = storage_guard
        .get_root(namespace_id, source_id)
        .await?
        .is_some();
    drop(storage_guard);

    // Enqueue before the caller settles the parent job so progress never
    // reports every stage idle between linked work. A child that already has
    // an extraction makes its job a cheap no-op.
    if top_level {
        index_queue
            .enqueue(namespace_id, source_id.to_string())
            .await;
    }

    for hash in linked {
        extract_queue.enqueue(namespace_id, hash.to_hex()).await;
    }

    Ok(())
}

/// Queue index reconciliation for an active root that already has an
/// extraction, so adding a membership for an extracted linked source does not
/// re-extract it.
async fn reconcile_extracted_root(
    storage: &RwLock<Storage>,
    index_queue: &IndexQueue,
    namespace_id: iroh_docs::NamespaceId,
    source_id: &str,
) -> anyhow::Result<()> {
    let storage_guard = storage.read().await;
    let is_root = storage_guard
        .get_root(namespace_id, source_id)
        .await?
        .is_some();
    let has_extraction = is_root
        && storage_guard
            .latest_extraction(namespace_id, source_id)
            .await?
            .is_some();
    drop(storage_guard);

    if has_extraction {
        index_queue
            .enqueue(namespace_id, source_id.to_string())
            .await;
    }
    Ok(())
}

/// Bring one active root's index record in one collection in line with storage.
///
/// Missing, deleted, or extraction-less roots evict the record. A projection
/// with no visible text evicts it too; non-empty text replaces it.
async fn reconcile_root(
    storage: &RwLock<Storage>,
    index_worker: &IndexWorkerHandle,
    namespace_id: iroh_docs::NamespaceId,
    collection_id: &str,
    root_id: &str,
) -> anyhow::Result<()> {
    let (root, latest) = {
        let storage_guard = storage.read().await;
        let root = storage_guard.get_root(namespace_id, root_id).await?;
        let latest = match root {
            Some(_) => {
                storage_guard
                    .latest_extraction(namespace_id, root_id)
                    .await?
            }
            None => None,
        };
        (root, latest)
    };

    index_worker
        .delete_document(collection_id.to_string(), root_id.to_string())
        .await?;

    let (Some(root), Some(latest)) = (root, latest) else {
        tracing::debug!(
            root_id = %root_id,
            "Root gone, deleted, or extraction unavailable; evicted stale index record"
        );
        return Ok(());
    };

    let content = latest.extraction.project_text().into_text();
    if content.trim().is_empty() {
        tracing::debug!(root_id = %root_id, "Root has no visible text to index");
        return Ok(());
    }

    let document = DocumentToIndex {
        id: document_external_id(collection_id, &root.id),
        document_id: root.id.clone(),
        document_name: root.name.clone(),
        content,
        extraction_hash: latest.hash.to_hex(),
        collection_id: collection_id.to_string(),
    };

    index_worker.index_documents(vec![document]).await
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use anyhow::Result;
    use iroh_blobs::Hash;
    use tokio::sync::mpsc;

    use super::*;
    use crate::parsers::{ExtractedSource, ExtractionBuilder, Format, Parser};
    use crate::pipeline::progress::ProgressTracker;
    use crate::text::{ParserId, SourceLocation, Unit};

    /// A queued extract job whose source was deleted before the worker picked
    /// it up is still terminal: progress settles as completed instead of
    /// staying active, and no source entries are recreated.
    #[tokio::test]
    async fn queued_extract_for_deleted_root_completes() {
        let temp_dir = tempfile::tempdir().unwrap();
        let storage = Arc::new(RwLock::new(Storage::open(temp_dir.path()).await.unwrap()));
        let (namespace_id, _) = storage
            .read()
            .await
            .create_collection("Progress Test")
            .await
            .unwrap();
        let root_id = storage
            .read()
            .await
            .add_root(namespace_id, "gone.pdf", "application/pdf", b"gone")
            .await
            .unwrap()
            .id;
        storage
            .read()
            .await
            .delete_root(namespace_id, &root_id)
            .await
            .unwrap();

        let (events_tx, _events_rx) = mpsc::unbounded_channel();
        let progress = ProgressTracker::new(events_tx);
        let extract_queue = ExtractQueue::new(progress.clone());
        let index_queue = IndexQueue::new(progress.clone());
        spawn_extract_workers(
            1,
            extract_queue.clone(),
            Arc::new(crate::parsers::default_registry()),
            storage.clone(),
            index_queue.clone(),
            progress.clone(),
            CancellationToken::new(),
        );

        let collection_id = namespace_id.to_string();
        extract_queue.enqueue(namespace_id, root_id.clone()).await;

        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let current = progress
                .get(&collection_id)
                .await
                .expect("collection progress");
            if !current.extract.is_active() {
                assert_eq!(current.extract.completed, 1);
                assert_eq!(current.extract.failed, 0);
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "extract progress never settled: {current:?}"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        assert!(
            tokio::time::timeout(Duration::from_millis(200), index_queue.recv())
                .await
                .is_err(),
            "deleted root was indexed"
        );

        let storage = storage.read().await;
        assert!(storage
            .get_root(namespace_id, &root_id)
            .await
            .unwrap()
            .is_none());
    }

    struct ParentParser;

    impl Parser for ParentParser {
        fn id(&self) -> ParserId {
            ParserId {
                name: "parent".to_string(),
            }
        }

        fn formats(&self) -> &'static [Format] {
            &[Format {
                mime: "application/x-parent",
                extensions: &["parent"],
            }]
        }

        fn extract(&self, _format: &Format, _source: &[u8]) -> Result<ParsedExtraction> {
            let mut builder = ExtractionBuilder::new(self.id());
            builder.push_markdown("parent text");
            builder.link(
                "child",
                ExtractedSource {
                    bytes: b"child text".to_vec(),
                    mime: "text/plain",
                },
            )?;
            builder.image(
                "image",
                ExtractedSource {
                    bytes: b"image bytes".to_vec(),
                    mime: "image/png",
                },
            )?;
            let markdown_len = builder.markdown_len();
            Ok(builder.finish(vec![Unit {
                location: SourceLocation::Page(1),
                spans: std::iter::once(0..markdown_len).collect(),
            }]))
        }
    }

    struct ChildParser;

    impl Parser for ChildParser {
        fn id(&self) -> ParserId {
            ParserId {
                name: "child".to_string(),
            }
        }

        fn formats(&self) -> &'static [Format] {
            &[Format {
                mime: "text/plain",
                extensions: &["txt"],
            }]
        }

        fn extract(&self, _format: &Format, _source: &[u8]) -> Result<ParsedExtraction> {
            let mut builder = ExtractionBuilder::new(self.id());
            builder.push_markdown("child text");
            let markdown_len = builder.markdown_len();
            Ok(builder.finish(vec![Unit {
                location: SourceLocation::Page(1),
                spans: std::iter::once(0..markdown_len).collect(),
            }]))
        }
    }

    /// A parent extraction registers every emitted linked source before
    /// publishing its links, queues extractable children as normal jobs, and
    /// leaves an unsupported image stored without an extraction or a failed
    /// job.
    #[tokio::test]
    async fn emits_register_links_and_queue_extractable_children() {
        let temp_dir = tempfile::tempdir().unwrap();
        let storage = Arc::new(RwLock::new(Storage::open(temp_dir.path()).await.unwrap()));
        let (namespace_id, _) = storage
            .read()
            .await
            .create_collection("Resource Test")
            .await
            .unwrap();
        let parent_id = storage
            .read()
            .await
            .add_root(
                namespace_id,
                "parent.parent",
                "application/x-parent",
                b"parent source",
            )
            .await
            .unwrap()
            .id;

        let (events_tx, _events_rx) = mpsc::unbounded_channel();
        let progress = ProgressTracker::new(events_tx);
        let extract_queue = ExtractQueue::new(progress.clone());
        let index_queue = IndexQueue::new(progress.clone());
        let registry =
            Arc::new(Registry::new(vec![Box::new(ParentParser), Box::new(ChildParser)]).unwrap());
        spawn_extract_workers(
            1,
            extract_queue.clone(),
            registry,
            storage.clone(),
            index_queue.clone(),
            progress.clone(),
            CancellationToken::new(),
        );

        extract_queue.enqueue(namespace_id, parent_id.clone()).await;

        let collection_id = namespace_id.to_string();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let current = progress
                .get(&collection_id)
                .await
                .expect("collection progress");
            if current.extract.completed == 2 && !current.extract.is_active() {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "linked extraction never settled: {current:?}"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(
            progress.get(&collection_id).await.unwrap().extract.failed,
            0
        );

        let storage = storage.read().await;
        let parent = storage
            .latest_extraction(namespace_id, &parent_id)
            .await
            .unwrap()
            .expect("parent extraction");
        let child_hash = Hash::new(b"child text");
        let image_hash = Hash::new(b"image bytes");
        assert!(parent.extraction.resources.contains(&child_hash));
        assert!(parent.extraction.resources.contains(&image_hash));

        let child = storage
            .latest_extraction(namespace_id, &child_hash.to_hex())
            .await
            .unwrap()
            .expect("extractable child was not extracted");
        assert_eq!(child.extraction.markdown, "child text");
        assert!(storage
            .latest_extraction(namespace_id, &image_hash.to_hex())
            .await
            .unwrap()
            .is_none());
        assert_eq!(
            storage
                .source(namespace_id, &image_hash.to_hex())
                .await
                .unwrap()
                .unwrap()
                .mime,
            "image/png"
        );
        assert_eq!(
            storage
                .source_bytes(namespace_id, &image_hash.to_hex())
                .await
                .unwrap(),
            Some(b"image bytes".to_vec())
        );

        let indexed = tokio::time::timeout(Duration::from_secs(1), index_queue.recv())
            .await
            .expect("top-level root was not queued for indexing")
            .expect("index job");
        assert_eq!(indexed.root_id, parent_id);
        assert!(
            tokio::time::timeout(Duration::from_millis(200), index_queue.recv())
                .await
                .is_err(),
            "a linked source was queued for root indexing"
        );
    }
}
