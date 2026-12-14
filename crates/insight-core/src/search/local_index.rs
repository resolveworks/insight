//! Async access to the disposable milli index.

use std::sync::Arc;

use anyhow::Context;
use milli::update::IndexerConfig;
use milli::Index;
use tokio::sync::Mutex;

use super::{
    delete_documents, delete_documents_by_collection, index_bodies_batch, write_catalog_batch,
    CatalogCommit, CatalogDocument, DocumentBody,
};

/// The device-local search index, if it could be opened.
#[derive(Clone)]
pub struct SearchIndex(Option<OpenIndex>);

#[derive(Clone)]
struct OpenIndex {
    reader: Arc<Index>,
    indexer: Arc<Mutex<IndexerConfig>>,
}

impl SearchIndex {
    /// Share a milli index with serialized writes and independent readers.
    pub fn new(index: Index) -> Self {
        Self(Some(OpenIndex {
            reader: Arc::new(index),
            indexer: Arc::new(Mutex::new(IndexerConfig::default())),
        }))
    }

    /// Continue with authoritative storage when search cannot be opened.
    pub(crate) fn unavailable() -> Self {
        Self(None)
    }

    /// The local reader, absent if this device cannot open search.
    pub fn reader(&self) -> Option<&Arc<Index>> {
        self.0.as_ref().map(|local| &local.reader)
    }

    /// Wait for writes after their producers have stopped. Readers remain valid.
    pub(crate) async fn drain(&self) {
        if let Some(local) = &self.0 {
            drop(local.indexer.lock().await);
        }
    }

    async fn write<T: Send + 'static>(
        &self,
        operation: impl FnOnce(&Index, &IndexerConfig) -> anyhow::Result<T> + Send + 'static,
    ) -> anyhow::Result<T> {
        let local = self.0.as_ref().context("Search is unavailable")?;
        // Wait in FIFO order without occupying a blocking thread. Once the
        // write is handed off, dropping the caller cannot cancel it or let a
        // later write (or shutdown) overtake it.
        let guard = local.indexer.clone().lock_owned().await;
        let reader = local.reader.clone();
        tokio::task::spawn_blocking(move || {
            // Drop this task's index reference before releasing the guard so
            // drain also covers the mapping, not just the transaction.
            let indexer = guard;
            let index = reader;
            operation(&index, &indexer)
        })
        .await
        .context("search index write task failed")?
    }

    /// Commit catalog metadata independently of evidence.
    pub(crate) async fn write_catalog(
        &self,
        documents: Vec<CatalogDocument>,
    ) -> anyhow::Result<CatalogCommit> {
        self.write(move |index, config| write_catalog_batch(index, config, documents))
            .await
    }

    /// Index whole bodies in one transaction.
    pub(crate) async fn index_bodies(&self, documents: Vec<DocumentBody>) -> anyhow::Result<()> {
        self.write(move |index, config| index_bodies_batch(index, config, documents))
            .await
    }

    /// Delete several documents' index records from one collection.
    ///
    /// Returns whether any records were deleted. Missing records are ignored.
    pub async fn delete_documents(
        &self,
        collection_id: String,
        document_ids: Vec<String>,
    ) -> anyhow::Result<bool> {
        self.write(move |index, config| {
            delete_documents(index, config, &collection_id, &document_ids)
        })
        .await
    }

    /// Delete every document index record in a collection, returning the count.
    pub(crate) async fn delete_collection_documents(
        &self,
        collection_id: String,
    ) -> anyhow::Result<usize> {
        self.write(move |index, config| {
            delete_documents_by_collection(index, config, &collection_id)
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::time::Duration;

    use super::*;
    use crate::search;
    use tempfile::tempdir;

    fn test_index() -> (tempfile::TempDir, SearchIndex) {
        let dir = tempdir().unwrap();
        let index = search::open_index(dir.path()).unwrap();
        (dir, SearchIndex::new(index))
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
    async fn failed_catalog_write_never_leaves_an_earlier_chunk_committed() {
        let (_dir, search_index) = test_index();
        let index = search_index.reader().unwrap();
        let mut documents: Vec<_> = (0..20).map(|id| document("col", &id.to_string())).collect();
        documents.push(document("col", "invalid id!"));

        assert!(search_index.write_catalog(documents).await.is_err());
        assert!(search::indexed_document_ids(index, "col")
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn failed_body_write_keeps_catalog_rows_but_does_not_make_them_searchable() {
        let (_dir, search_index) = test_index();
        let index = search_index.reader().unwrap();
        search_index
            .write_catalog(vec![document("col", "doc1"), document("col", "doc2")])
            .await
            .unwrap();
        assert!(search_index
            .index_bodies(vec![
                body("doc1", "test-revision"),
                body("doc2", "different-revision")
            ])
            .await
            .is_err());
        assert_eq!(
            search::indexed_document_ids(index, "col").unwrap(),
            HashSet::from(["doc1".into(), "doc2".into()])
        );
        let result = search::search_index(
            index,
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
        assert!(search::get_collection_terms(index, "col", 10)
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn document_deletion_is_scoped_to_collection() {
        let (_dir, search_index) = test_index();
        let index = search_index.reader().unwrap();
        search_index
            .write_catalog(vec![document("col1", "doc1"), document("col2", "doc1")])
            .await
            .unwrap();

        let deleted = search_index
            .delete_documents("col1".to_string(), vec!["doc1".to_string()])
            .await
            .unwrap();
        assert!(deleted);
        assert!(search::indexed_document_ids(index, "col1")
            .unwrap()
            .is_empty());
        assert_eq!(
            search::indexed_document_ids(index, "col2").unwrap(),
            HashSet::from(["doc1".into()])
        );
    }

    #[tokio::test]
    async fn drain_commits_a_submitted_write_even_after_the_caller_drops_it() {
        let (dir, search_index) = test_index();
        let blocker = search_index.reader().unwrap().write_txn().unwrap();
        {
            let write = search_index.write_catalog(vec![document("col", "doc1")]);
            tokio::pin!(write);
            // Submit the write while LMDB cannot commit it yet, then stop
            // awaiting its result.
            assert!(futures::poll!(&mut write).is_pending());
        }
        {
            let drain = search_index.drain();
            tokio::pin!(drain);
            assert!(futures::poll!(&mut drain).is_pending());
            drop(blocker);
            tokio::time::timeout(Duration::from_secs(10), drain)
                .await
                .expect("the submitted write must finish before drain returns");
        }
        drop(search_index);

        let reopened = search::open_index(dir.path()).unwrap();
        assert_eq!(
            search::indexed_document_ids(&reopened, "col").unwrap(),
            HashSet::from(["doc1".into()])
        );
    }
}
