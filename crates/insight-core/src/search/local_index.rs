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

/// The device-local search index.
#[derive(Clone)]
pub struct SearchIndex {
    reader: Arc<Index>,
    indexer: Arc<Mutex<IndexerConfig>>,
}

impl SearchIndex {
    /// Share a milli index with serialized writes and independent readers.
    pub fn new(index: Index) -> Self {
        Self {
            reader: Arc::new(index),
            indexer: Arc::new(Mutex::new(IndexerConfig::default())),
        }
    }

    /// The local index for reads independent of the write queue.
    pub fn reader(&self) -> &Arc<Index> {
        &self.reader
    }

    /// Wait for writes after their producers have stopped. Readers remain valid.
    pub(crate) async fn drain(&self) {
        drop(self.indexer.lock().await);
    }

    async fn write<T: Send + 'static>(
        &self,
        operation: impl FnOnce(&Index, &IndexerConfig) -> anyhow::Result<T> + Send + 'static,
    ) -> anyhow::Result<T> {
        // Wait in FIFO order without occupying a blocking thread. Once the
        // write is handed off, dropping the caller cannot cancel it or let a
        // later write (or shutdown) overtake it.
        let guard = self.indexer.clone().lock_owned().await;
        let reader = self.reader.clone();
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

    /// Index whole bodies in one transaction and return the IDs with partial coverage.
    pub(crate) async fn index_bodies(
        &self,
        documents: Vec<DocumentBody>,
    ) -> anyhow::Result<Vec<String>> {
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
    use crate::research::{DocumentStatus, DocumentSummary, MembershipView};
    use crate::search;
    use iroh_blobs::Hash;
    use tempfile::tempdir;

    fn test_index() -> (tempfile::TempDir, SearchIndex) {
        let dir = tempdir().unwrap();
        let index = search::open_index(dir.path()).unwrap();
        (dir, SearchIndex::new(index))
    }

    fn document(collection_id: &str, document_id: &str) -> CatalogDocument {
        CatalogDocument {
            collection_id: collection_id.to_string(),
            selected_revision: Some("test-revision".to_string()),
            membership_hash: Some(Hash::new(b"membership")),
            selection_hash: Some(Hash::new(b"selection")),
            summary: DocumentSummary {
                id: document_id.to_string(),
                name: Some("test.pdf".to_string()),
                membership: Some(MembershipView::Active),
                imported_by: None,
                imported_at: None,
                status: DocumentStatus::Selected {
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
            selected_revision: revision.to_string(),
            collection_id: "col".to_string(),
        }
    }

    #[tokio::test]
    async fn an_unnamed_member_hides_but_does_not_discard_its_indexed_revision() {
        let (_dir, index) = test_index();
        let visible = || {
            search::catalog_window(index.reader(), "col", false, "", 0, 10, None)
                .unwrap()
                .documents
        };
        index
            .write_catalog(vec![document("col", "doc")])
            .await
            .unwrap();
        index
            .index_bodies(vec![body("doc", "test-revision")])
            .await
            .unwrap();
        let mut unresolved = document("col", "doc");
        unresolved.summary.name = None;
        unresolved.summary.membership = None;
        unresolved.summary.status = DocumentStatus::WaitingForContent;
        unresolved.membership_hash = None;
        index.write_catalog(vec![unresolved]).await.unwrap();
        assert_eq!(visible()[0].name, None);
        assert_eq!(visible()[0].partially_indexed, None);
        index
            .write_catalog(vec![document("col", "doc")])
            .await
            .unwrap();
        assert_eq!(visible()[0].partially_indexed, Some(false));
    }

    #[tokio::test]
    async fn failed_catalog_write_never_leaves_an_earlier_chunk_committed() {
        let (_dir, search_index) = test_index();
        let index = search_index.reader();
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
        let index = search_index.reader();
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
        let index = search_index.reader();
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
        let blocker = search_index.reader().write_txn().unwrap();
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
