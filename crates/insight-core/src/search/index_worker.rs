//! Index worker for milli search operations.
//!
//! Owns the milli Index and IndexerConfig, processing write operations
//! in a dedicated thread to avoid blocking the async runtime.
//!
//! LMDB (used by milli) only allows one writer at a time, so serializing
//! writes through a single worker is both correct and efficient.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::thread;

use anyhow::Context;
use milli::update::{ClearDocuments, IndexerConfig};
use milli::Index;
use tokio::sync::{mpsc, oneshot};

use super::{
    delete_document, delete_documents, delete_documents_by_collection, index_bodies_batch,
    write_catalog_batch, CatalogCommit, CatalogDocument, DocumentBody,
};

/// Rendered collection-term context, cleared when a collection's documents change.
pub type TermsCache = Arc<Mutex<HashMap<String, String>>>;

/// Request to the index worker.
enum IndexRequest {
    /// Stop after every request queued before this one.
    Shutdown { response_tx: oneshot::Sender<()> },
    /// Commit metadata, leaving a current body in place.
    Catalog {
        documents: Vec<CatalogDocument>,
        response_tx: oneshot::Sender<anyhow::Result<CatalogCommit>>,
    },
    /// Update a batch of catalog rows with evidence in one transaction.
    IndexBodies {
        documents: Vec<DocumentBody>,
        response_tx: oneshot::Sender<anyhow::Result<HashSet<String>>>,
    },
    /// Delete a document's index record in one collection.
    DeleteDocument {
        collection_id: String,
        document_id: String,
        response_tx: oneshot::Sender<anyhow::Result<bool>>,
    },
    /// Delete several documents' index records from one collection.
    DeleteDocuments {
        collection_id: String,
        document_ids: Vec<String>,
        response_tx: oneshot::Sender<anyhow::Result<bool>>,
    },
    /// Clear all documents and install the current catalog settings.
    ResetCatalog {
        response_tx: oneshot::Sender<anyhow::Result<()>>,
    },
    /// Delete every document index record in a collection.
    DeleteCollection {
        collection_id: String,
        response_tx: oneshot::Sender<anyhow::Result<usize>>,
    },
}

/// Handle to send requests to the index worker.
///
/// The worker stops when all handles are dropped (channel closes), or when
/// [`IndexWorkerHandle::shutdown`] stops it and waits for its thread.
#[derive(Clone)]
pub struct IndexWorkerHandle {
    worker: Arc<Worker>,
    terms_cache: TermsCache,
}

/// The worker's channel and thread.
struct Worker {
    tx: mpsc::Sender<IndexRequest>,
    /// The thread, until it is stopped and joined by a shutdown. The lock is
    /// held across the join, so a concurrent shutdown waits for the one that is
    /// already stopping the worker instead of returning as soon as it sees the
    /// handle taken.
    join: tokio::sync::Mutex<Option<thread::JoinHandle<()>>>,
}

impl IndexWorkerHandle {
    /// Stop the worker and wait for its thread to finish.
    ///
    /// Every request queued before this one is processed first, so a shutdown
    /// never loses an index write that was already accepted. Once this returns
    /// the worker no longer holds the index, which is what lets the same search
    /// directory be opened again in this process.
    ///
    /// Calling this more than once, including concurrently, is a no-op that
    /// returns only after the thread has been joined.
    pub async fn shutdown(&self) -> anyhow::Result<()> {
        let mut join = self.worker.join.lock().await;
        let Some(thread) = join.take() else {
            return Ok(());
        };

        let (response_tx, response_rx) = oneshot::channel();
        if self
            .worker
            .tx
            .send(IndexRequest::Shutdown { response_tx })
            .await
            .is_ok()
        {
            response_rx.await.ok();
        }

        tokio::task::spawn_blocking(move || thread.join())
            .await
            .context("index worker join task failed")?
            .map_err(|_| anyhow::anyhow!("index worker thread panicked"))?;
        tracing::info!("Index worker shut down");
        Ok(())
    }

    /// The rendered term context cache invalidated by this worker's writes.
    pub fn terms_cache(&self) -> TermsCache {
        self.terms_cache.clone()
    }

    /// Commit catalog metadata independently of evidence.
    pub(crate) async fn write_catalog(
        &self,
        documents: Vec<CatalogDocument>,
    ) -> anyhow::Result<CatalogCommit> {
        let (response_tx, response_rx) = oneshot::channel();
        self.worker
            .tx
            .send(IndexRequest::Catalog {
                documents,
                response_tx,
            })
            .await
            .map_err(|_| anyhow::anyhow!("Index worker channel closed"))?;
        response_rx
            .await
            .map_err(|_| anyhow::anyhow!("Index worker dropped response"))?
    }

    /// Index whole bodies and return the collections updated by the commit.
    pub(crate) async fn index_bodies(
        &self,
        documents: Vec<DocumentBody>,
    ) -> anyhow::Result<HashSet<String>> {
        let (response_tx, response_rx) = oneshot::channel();
        self.worker
            .tx
            .send(IndexRequest::IndexBodies {
                documents,
                response_tx,
            })
            .await
            .map_err(|_| anyhow::anyhow!("Index worker channel closed"))?;
        response_rx
            .await
            .map_err(|_| anyhow::anyhow!("Index worker dropped response"))?
    }

    /// Delete a document's index record in one collection.
    ///
    /// Returns whether a record was deleted.
    pub async fn delete_document(
        &self,
        collection_id: String,
        document_id: String,
    ) -> anyhow::Result<bool> {
        let (response_tx, response_rx) = oneshot::channel();
        self.worker
            .tx
            .send(IndexRequest::DeleteDocument {
                collection_id,
                document_id,
                response_tx,
            })
            .await
            .map_err(|_| anyhow::anyhow!("Index worker channel closed"))?;
        response_rx
            .await
            .map_err(|_| anyhow::anyhow!("Index worker dropped response"))?
    }

    /// Delete several documents' index records from one collection.
    ///
    /// Returns whether any records were deleted. Missing records are ignored.
    pub async fn delete_documents(
        &self,
        collection_id: String,
        document_ids: Vec<String>,
    ) -> anyhow::Result<bool> {
        let (response_tx, response_rx) = oneshot::channel();
        self.worker
            .tx
            .send(IndexRequest::DeleteDocuments {
                collection_id,
                document_ids,
                response_tx,
            })
            .await
            .map_err(|_| anyhow::anyhow!("Index worker channel closed"))?;
        response_rx
            .await
            .map_err(|_| anyhow::anyhow!("Index worker dropped response"))?
    }

    /// Clear all documents and install the current catalog settings. Returns after commit.
    pub(crate) async fn reset_catalog(&self) -> anyhow::Result<()> {
        let (response_tx, response_rx) = oneshot::channel();
        self.worker
            .tx
            .send(IndexRequest::ResetCatalog { response_tx })
            .await
            .map_err(|_| anyhow::anyhow!("Index worker channel closed"))?;
        response_rx
            .await
            .map_err(|_| anyhow::anyhow!("Index worker dropped response"))?
    }

    /// Delete every document index record in a collection.
    ///
    /// Returns the number of records deleted.
    pub async fn delete_collection(&self, collection_id: String) -> anyhow::Result<usize> {
        let (response_tx, response_rx) = oneshot::channel();
        self.worker
            .tx
            .send(IndexRequest::DeleteCollection {
                collection_id,
                response_tx,
            })
            .await
            .map_err(|_| anyhow::anyhow!("Index worker channel closed"))?;
        response_rx
            .await
            .map_err(|_| anyhow::anyhow!("Index worker dropped response"))?
    }
}

/// Spawn the index worker.
///
/// The worker runs in a dedicated OS thread, processing index write operations
/// without blocking the async runtime. This is necessary because milli uses
/// LMDB (blocking I/O) and rayon (blocking thread pool).
///
/// Returns a handle to send requests to the worker. The worker stops when all
/// handles are dropped (channel closes), or through
/// [`IndexWorkerHandle::shutdown`].
pub fn spawn_index_worker(index: Arc<Index>, indexer_config: IndexerConfig) -> IndexWorkerHandle {
    let (tx, mut rx) = mpsc::channel::<IndexRequest>(64);
    let terms_cache = TermsCache::default();
    let worker_terms_cache = terms_cache.clone();

    let join = thread::Builder::new()
        .name("index-worker".into())
        .spawn(move || {
            tracing::info!("Index worker started");

            // Process requests until the channel closes or a shutdown is
            // queued behind every write accepted before it.
            while let Some(request) = rx.blocking_recv() {
                match request {
                    IndexRequest::Shutdown { response_tx } => {
                        let _ = response_tx.send(());
                        break;
                    }
                    request => {
                        process_request(&index, &indexer_config, &worker_terms_cache, request)
                    }
                }
            }

            tracing::info!("Index worker stopped");
        })
        .expect("Failed to spawn index worker thread");

    IndexWorkerHandle {
        worker: Arc::new(Worker {
            tx,
            join: tokio::sync::Mutex::new(Some(join)),
        }),
        terms_cache,
    }
}

/// Process a single index request.
fn process_request(
    index: &Index,
    indexer_config: &IndexerConfig,
    terms_cache: &TermsCache,
    request: IndexRequest,
) {
    match request {
        IndexRequest::Shutdown { .. } => {
            unreachable!("shutdown is handled by the worker's request loop")
        }
        IndexRequest::Catalog {
            documents,
            response_tx,
        } => {
            let result = write_catalog_batch(index, indexer_config, documents).map(
                |(commit, changed_terms)| {
                    if !changed_terms.is_empty() {
                        invalidate_terms(terms_cache, &changed_terms);
                    }
                    commit
                },
            );
            let _ = response_tx.send(result);
        }
        IndexRequest::IndexBodies {
            documents,
            response_tx,
        } => {
            let collections = documents
                .iter()
                .map(|document| document.collection_id.clone())
                .collect();
            let result = index_bodies_batch(index, indexer_config, documents).map(|()| {
                invalidate_terms(terms_cache, &collections);
                collections
            });
            let _ = response_tx.send(result);
        }

        IndexRequest::DeleteDocument {
            collection_id,
            document_id,
            response_tx,
        } => {
            tracing::debug!(
                collection_id = %collection_id,
                document_id = %document_id,
                "Processing delete document request"
            );

            let result = delete_document(index, indexer_config, &collection_id, &document_id);

            if let Err(ref e) = result {
                tracing::error!(
                    collection_id = %collection_id,
                    document_id = %document_id,
                    error = %e,
                    "Failed to delete document"
                );
            } else if let Ok(deleted) = result {
                terms_cache
                    .lock()
                    .expect("terms cache lock poisoned")
                    .remove(&collection_id);
                tracing::debug!(
                    collection_id = %collection_id,
                    document_id = %document_id,
                    deleted,
                    "Deleted document"
                );
            }

            let _ = response_tx.send(result);
        }

        IndexRequest::DeleteDocuments {
            collection_id,
            document_ids,
            response_tx,
        } => {
            tracing::debug!(
                collection_id = %collection_id,
                document_count = document_ids.len(),
                "Processing delete documents request"
            );

            let result = delete_documents(index, indexer_config, &collection_id, &document_ids);

            if let Err(ref e) = result {
                tracing::error!(
                    collection_id = %collection_id,
                    error = %e,
                    "Failed to delete documents"
                );
            } else if let Ok(true) = result {
                terms_cache
                    .lock()
                    .expect("terms cache lock poisoned")
                    .remove(&collection_id);
            }

            let _ = response_tx.send(result);
        }

        IndexRequest::ResetCatalog { response_tx } => {
            let result = (|| -> anyhow::Result<()> {
                let mut txn = index.write_txn()?;
                ClearDocuments::new(&mut txn, index).execute()?;
                super::configure_catalog(&mut txn, index, indexer_config)?;
                txn.commit()?;
                terms_cache
                    .lock()
                    .expect("terms cache lock poisoned")
                    .clear();
                Ok(())
            })();
            let _ = response_tx.send(result);
        }

        IndexRequest::DeleteCollection {
            collection_id,
            response_tx,
        } => {
            tracing::debug!(collection_id = %collection_id, "Processing delete collection request");

            let result = delete_documents_by_collection(index, indexer_config, &collection_id);

            if let Err(ref e) = result {
                tracing::error!(collection_id = %collection_id, error = %e, "Failed to delete collection documents");
            } else if let Ok(count) = result {
                terms_cache
                    .lock()
                    .expect("terms cache lock poisoned")
                    .remove(&collection_id);
                tracing::debug!(collection_id = %collection_id, deleted = count, "Deleted collection documents");
            }

            let _ = response_tx.send(result);
        }
    }
}

fn invalidate_terms(cache: &TermsCache, collections: &HashSet<String>) {
    let mut cache = cache.lock().expect("terms cache lock poisoned");
    for id in collections {
        cache.remove(id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search;
    use tempfile::tempdir;

    fn test_index() -> (tempfile::TempDir, Arc<Index>, IndexerConfig) {
        let dir = tempdir().unwrap();
        let index = search::open_index(dir.path()).unwrap();
        let config = IndexerConfig::default();
        (dir, Arc::new(index), config)
    }

    fn document(collection_id: &str, document_id: &str) -> CatalogDocument {
        use crate::research::{DocumentStatus, DocumentSummary, MembershipView};
        CatalogDocument {
            collection_id: collection_id.to_string(),
            selected_revision: Some("test-revision".to_string()),
            summary: DocumentSummary {
                id: document_id.to_string(),
                name: Some("test.pdf".to_string()),
                membership: Some(MembershipView::Active),
                imported_by: None,
                imported_at: None,
                status: DocumentStatus::Ready {
                    mime: "text/plain".to_string(),
                },
                partially_indexed: None,
            },
        }
    }

    fn body(document_id: &str, revision: &str) -> DocumentBody {
        DocumentBody {
            document_id: document_id.to_string(),
            content: "indexed evidence".to_string(),
            result_revision: revision.to_string(),
            collection_id: "col".to_string(),
        }
    }

    #[tokio::test]
    async fn failed_catalog_request_never_leaves_an_earlier_chunk_committed() {
        let (_dir, index, config) = test_index();
        let handle = spawn_index_worker(index.clone(), config);
        let mut documents: Vec<_> = (0..20).map(|id| document("col", &id.to_string())).collect();
        documents.push(document("col", "invalid id!"));

        assert!(handle.write_catalog(documents).await.is_err());
        assert!(search::indexed_document_ids(&index, "col")
            .unwrap()
            .is_empty());
        handle.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn failed_body_request_keeps_catalog_rows_but_does_not_make_them_searchable() {
        let (_dir, index, config) = test_index();
        let handle = spawn_index_worker(index.clone(), config);
        handle
            .write_catalog(vec![document("col", "doc1"), document("col", "doc2")])
            .await
            .unwrap();
        assert!(handle
            .index_bodies(vec![
                body("doc1", "test-revision"),
                body("doc2", "different-revision")
            ])
            .await
            .is_err());
        assert_eq!(
            search::indexed_document_ids(&index, "col").unwrap(),
            HashSet::from(["doc1".into(), "doc2".into()])
        );
        let result = search::search_index(
            &index,
            search::SearchParams {
                query: "test",
                limit: 10,
                offset: 0,
                collection_id: "col",
            },
        )
        .unwrap();
        assert_eq!(
            result.total_hits, 0,
            "even a filename match must not qualify for Research"
        );
        assert!(search::get_collection_terms(&index, "col", 10)
            .unwrap()
            .is_empty());
        handle.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn test_index_worker_delete_is_scoped_to_collection() {
        let (_dir, index, config) = test_index();
        let handle = spawn_index_worker(index.clone(), config);
        handle
            .write_catalog(vec![document("col1", "doc1"), document("col2", "doc1")])
            .await
            .unwrap();

        let deleted = handle
            .delete_document("col1".to_string(), "doc1".to_string())
            .await
            .unwrap();
        assert!(deleted);
        assert!(search::indexed_document_ids(&index, "col1")
            .unwrap()
            .is_empty());
        assert_eq!(
            search::indexed_document_ids(&index, "col2").unwrap(),
            HashSet::from(["doc1".into()])
        );
        handle.shutdown().await.unwrap();
    }
}
