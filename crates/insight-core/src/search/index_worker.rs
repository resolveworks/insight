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
    delete_document, delete_documents, delete_documents_by_collection, index_documents_batch,
    DocumentToIndex,
};

/// Rendered collection-term context, cleared when a collection's documents change.
pub type TermsCache = Arc<Mutex<HashMap<String, String>>>;

/// Request to the index worker.
pub enum IndexRequest {
    /// Stop after every request queued before this one.
    Shutdown { response_tx: oneshot::Sender<()> },
    /// Index a batch of whole documents in one transaction.
    Index {
        documents: Vec<DocumentToIndex>,
        response_tx: oneshot::Sender<anyhow::Result<()>>,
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
        response_tx: oneshot::Sender<anyhow::Result<()>>,
    },
    /// Read what a document's index record currently holds.
    Identity {
        collection_id: String,
        document_id: String,
        response_tx: oneshot::Sender<anyhow::Result<Option<(String, String)>>>,
    },
    /// Clear all documents while retaining index settings.
    ClearDocuments {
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

    /// Index a batch of whole documents in one transaction.
    ///
    /// Returns after the commit or failure of that transaction.
    pub async fn index_documents(&self, documents: Vec<DocumentToIndex>) -> anyhow::Result<()> {
        let (response_tx, response_rx) = oneshot::channel();
        self.worker
            .tx
            .send(IndexRequest::Index {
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
    /// Records that are not there are not an error.
    pub async fn delete_documents(
        &self,
        collection_id: String,
        document_ids: Vec<String>,
    ) -> anyhow::Result<()> {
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

    /// The revision and filename a document's index record holds, when it has
    /// one.
    ///
    /// Reads the two fields a reconciliation compares, not the content, so
    /// deciding a record is already current never reads a document body.
    pub async fn indexed_identity(
        &self,
        collection_id: &str,
        document_id: &str,
    ) -> anyhow::Result<Option<(String, String)>> {
        let (response_tx, response_rx) = oneshot::channel();
        self.worker
            .tx
            .send(IndexRequest::Identity {
                collection_id: collection_id.to_string(),
                document_id: document_id.to_string(),
                response_tx,
            })
            .await
            .map_err(|_| anyhow::anyhow!("Index worker channel closed"))?;
        response_rx
            .await
            .map_err(|_| anyhow::anyhow!("Index worker dropped response"))?
    }

    /// Clear all documents while retaining index settings. Returns after commit.
    pub async fn clear_documents(&self) -> anyhow::Result<()> {
        let (response_tx, response_rx) = oneshot::channel();
        self.worker
            .tx
            .send(IndexRequest::ClearDocuments { response_tx })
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
        IndexRequest::Index {
            documents,
            response_tx,
        } => {
            let document_count = documents.len();
            tracing::debug!(document_count, "Processing index request");

            let collections: HashSet<String> = documents
                .iter()
                .map(|document| document.collection_id.clone())
                .collect();
            let result = index_documents_batch(index, indexer_config, documents);

            if let Err(ref e) = result {
                tracing::error!(error = %e, "Failed to index documents");
            } else {
                let mut cache = terms_cache.lock().expect("terms cache lock poisoned");
                for collection_id in collections {
                    cache.remove(&collection_id);
                }
                tracing::debug!(document_count, "Indexed documents successfully");
            }

            // Send response (ignore if receiver dropped)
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
            } else {
                terms_cache
                    .lock()
                    .expect("terms cache lock poisoned")
                    .remove(&collection_id);
            }

            let _ = response_tx.send(result);
        }

        IndexRequest::Identity {
            collection_id,
            document_id,
            response_tx,
        } => {
            let result = super::indexed_identity(index, &collection_id, &document_id);
            let _ = response_tx.send(result);
        }

        IndexRequest::ClearDocuments { response_tx } => {
            let result = (|| -> anyhow::Result<()> {
                let mut txn = index.write_txn()?;
                ClearDocuments::new(&mut txn, index).execute()?;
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

    fn document(collection_id: &str, document_id: &str, content: &str) -> DocumentToIndex {
        DocumentToIndex {
            id: search::document_external_id(collection_id, document_id),
            document_id: document_id.to_string(),
            document_name: "test.pdf".to_string(),
            content: content.to_string(),
            result_revision: "test-revision".to_string(),
            collection_id: collection_id.to_string(),
        }
    }

    #[tokio::test]
    async fn failed_index_request_never_leaves_an_earlier_chunk_committed() {
        let (_dir, index, config) = test_index();
        let handle = spawn_index_worker(index.clone(), config);
        let mut documents: Vec<_> = (0..20)
            .map(|id| document("col", &id.to_string(), "valid content"))
            .collect();
        documents.push(document("col", "invalid id!", "bad primary key"));

        assert!(handle.index_documents(documents).await.is_err());
        assert!(search::indexed_document_ids(&index, "col")
            .unwrap()
            .is_empty());
        handle.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn test_index_worker_delete_is_scoped_to_collection() {
        let (_dir, index, config) = test_index();
        let handle = spawn_index_worker(index.clone(), config);

        let documents = vec![
            document("col1", "doc1", "First collection content"),
            document("col2", "doc1", "Second collection content"),
        ];
        handle.index_documents(documents).await.unwrap();

        let deleted = handle
            .delete_document("col1".to_string(), "doc1".to_string())
            .await
            .unwrap();
        assert!(deleted);

        assert!(search::get_indexed_document_by_external_id(
            &index,
            &search::document_external_id("col1", "doc1")
        )
        .unwrap()
        .is_none());
        assert!(search::get_indexed_document_by_external_id(
            &index,
            &search::document_external_id("col2", "doc1")
        )
        .unwrap()
        .is_some());
    }
}
