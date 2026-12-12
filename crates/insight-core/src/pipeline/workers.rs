//! Batched reconciliation of the disposable search index.

use std::collections::HashMap;
use std::sync::Arc;

use anyhow::Context;
use futures::TryStreamExt;
use iroh_docs::NamespaceId;
use tokio::sync::{Mutex, RwLock};
use tokio_util::sync::CancellationToken;

use crate::research::summary_of;
use crate::search::{CatalogDocument, DocumentBody, IndexWorkerHandle};
use crate::storage::{DocumentHead, ResultState, Storage};

use super::index_queue::IndexQueue;
use super::progress::ProgressTracker;
use super::types::IndexJob;

// Whole-document content is larger than typical milli records; keep the
// documents in one transaction bounded as well as the queue's active work.
const INDEX_BATCH: usize = 20;

/// Start the index worker. Artifact acquisition, never content-ready events,
/// schedules the follow-up when selected content is unavailable.
pub fn spawn_index_worker(
    queue: IndexQueue,
    storage: Arc<RwLock<Storage>>,
    index_worker: IndexWorkerHandle,
    index_lane: Arc<Mutex<()>>,
    progress: ProgressTracker,
    cancel: CancellationToken,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        while let Some(jobs) = queue.recv_batch(INDEX_BATCH, &cancel).await {
            let batch = async {
                // Wait without holding storage. Work queued during a rebuild
                // must read current heads, not write a pre-rebuild snapshot.
                let _lane = index_lane.lock().await;
                reconcile_batch(&storage, &index_worker, &progress, &cancel, jobs).await;
            };
            tokio::pin!(batch);
            tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    queue.stop_admission().await;
                    // A request sent to the writer may still commit. Keep its
                    // acknowledgement alive and join it before draining the queue.
                    batch.await;
                    break;
                }
                () = &mut batch => {}
            }
        }
        queue.shutdown().await;
    })
}

async fn reconcile_batch(
    storage: &RwLock<Storage>,
    index_worker: &IndexWorkerHandle,
    progress: &ProgressTracker,
    cancel: &CancellationToken,
    jobs: Vec<IndexJob>,
) {
    let mut members = Vec::new();
    let mut evictions: HashMap<String, Vec<String>> = HashMap::new();
    let mut errors = Vec::new();
    for job in &jobs {
        if cancel.is_cancelled() {
            break;
        }
        match storage
            .read()
            .await
            .document_head(job.namespace_id, &job.document_id)
            .await
        {
            Ok(Some(head)) => members.push((job.namespace_id, head)),
            Ok(None) => evictions
                .entry(job.namespace_id.to_string())
                .or_default()
                .push(job.document_id.clone()),
            Err(error) => errors.push(error.context(format!(
                "read head for {}/{}",
                job.namespace_id, job.document_id
            ))),
        }
    }

    errors.extend(reconcile_members(storage, index_worker, Some(progress), cancel, members).await);
    for (collection, ids) in evictions {
        if cancel.is_cancelled() {
            break;
        }
        match index_worker.delete_documents(collection.clone(), ids).await {
            Ok(true) => progress.catalog_changed(&collection).await,
            Ok(false) => {}
            Err(error) => {
                errors.push(error.context(format!("evict absent members of {collection}")))
            }
        }
    }
    for error in errors {
        tracing::error!(error = %format_args!("{error:#}"), "Index reconciliation failed");
    }
    for job in jobs {
        progress
            .finish_background(&job.namespace_id.to_string())
            .await;
    }
}

/// Populate a cleared index from local iroh membership and available evidence.
/// The caller excludes normal reconciliation for the duration of the rebuild.
pub(super) async fn rebuild_documents(
    storage: &RwLock<Storage>,
    index_worker: &IndexWorkerHandle,
) -> anyhow::Result<()> {
    let namespaces: Vec<_> = storage
        .read()
        .await
        .docs()
        .list()
        .await?
        .map_ok(|(namespace, _)| namespace)
        .try_collect()
        .await?;
    let cancel = CancellationToken::new();
    for namespace in namespaces {
        let mut heads = storage
            .read()
            .await
            .document_heads(namespace)
            .await?
            .into_iter();
        loop {
            let members: Vec<_> = heads
                .by_ref()
                .take(INDEX_BATCH)
                .map(|head| (namespace, head))
                .collect();
            if members.is_empty() {
                break;
            }
            if let Some(error) = reconcile_members(storage, index_worker, None, &cancel, members)
                .await
                .into_iter()
                .next()
            {
                return Err(error);
            }
        }
    }
    Ok(())
}

/// Refresh changed rows after local membership writes. Return the IDs that
/// still need evidence indexing. The caller holds the lane through the commit.
pub(super) async fn reconcile_document_catalogs<'a>(
    storage: &RwLock<Storage>,
    index_worker: &IndexWorkerHandle,
    namespace: NamespaceId,
    document_ids: &[&'a str],
) -> anyhow::Result<Vec<&'a str>> {
    let mut catalog = Vec::with_capacity(document_ids.len());
    let mut members = Vec::with_capacity(document_ids.len());
    let mut absent = Vec::new();
    {
        let storage = storage.read().await;
        let heads = storage.document_heads_for(namespace, document_ids).await?;
        for (&id, head) in document_ids.iter().zip(heads) {
            match head {
                Ok(Some(head)) => {
                    let (document, artifact_error) =
                        catalog_document(&storage, namespace, &head).await;
                    if let Some(error) = artifact_error {
                        tracing::error!(error = %format_args!("{error:#}"), "Catalog reconciliation failed");
                    }
                    catalog.push(document);
                    members.push(id);
                }
                Ok(None) => absent.push(id.to_owned()),
                Err(error) => tracing::error!(
                    %namespace, %id, error = %format_args!("{error:#}"), "Reading winning head failed"
                ),
            }
        }
    }
    if !absent.is_empty() {
        if let Err(error) = index_worker
            .delete_documents(namespace.to_string(), absent)
            .await
        {
            tracing::error!(%namespace, error = %format_args!("{error:#}"), "Evicting absent catalog members failed");
        }
    }
    if catalog.is_empty() {
        return Ok(Vec::new());
    }
    let commit = index_worker
        .write_catalog(catalog)
        .await
        .context("commit catalog metadata")?;
    Ok(members
        .into_iter()
        .zip(commit.needs_body)
        .filter_map(|(id, needed)| needed.then_some(id))
        .collect())
}

/// Project the winning head without reading evidence bodies. A failed
/// completeness check still leaves enough information to write the metadata.
async fn catalog_document(
    storage: &Storage,
    namespace: NamespaceId,
    head: &DocumentHead,
) -> (CatalogDocument, Option<anyhow::Error>) {
    let selected_revision = match &head.result {
        ResultState::Ready { revision, .. } => Some(revision.as_str()),
        _ => None,
    };
    let (evidence_available, error) = match selected_revision.filter(|_| head.record.is_some()) {
        Some(revision) => match storage.artifact_complete(revision).await {
            Ok(complete) => (complete, None),
            Err(error) => (
                false,
                Some(error.context(format!(
                    "check selected artifact {revision} for {namespace}/{}",
                    head.id
                ))),
            ),
        },
        None => (false, None),
    };
    let catalog = CatalogDocument {
        collection_id: namespace.to_string(),
        summary: summary_of(head, evidence_available, None),
        selected_revision: selected_revision.map(str::to_owned),
    };
    (catalog, error)
}

/// Reconcile known members in two commits, so evidence reads and writes never
/// roll back the metadata. Failure of an individual artifact doesn't skip the
/// rest of the batch. Rebuilds refresh explicitly and do not report progress
/// here. Neither mode downloads content or invokes an extractor.
async fn reconcile_members(
    storage: &RwLock<Storage>,
    index_worker: &IndexWorkerHandle,
    progress: Option<&ProgressTracker>,
    cancel: &CancellationToken,
    members: Vec<(NamespaceId, DocumentHead)>,
) -> Vec<anyhow::Error> {
    let mut errors = Vec::new();
    if members.is_empty() {
        return errors;
    }
    let mut catalog = Vec::with_capacity(members.len());
    {
        let storage = storage.read().await;
        for (namespace, head) in &members {
            if cancel.is_cancelled() {
                return errors;
            }
            let (document, artifact_error) = catalog_document(&storage, *namespace, head).await;
            catalog.push(document);
            errors.extend(artifact_error);
        }
    }
    if cancel.is_cancelled() {
        return errors;
    }
    let commit = match index_worker.write_catalog(catalog).await {
        Ok(commit) => commit,
        Err(error) => {
            errors.push(error.context("commit catalog metadata"));
            return errors;
        }
    };

    if let Some(progress) = progress {
        for collection in commit.changed_collections {
            progress.catalog_changed(&collection).await;
        }
    }

    let mut bodies = Vec::new();
    if commit.needs_body.contains(&true) {
        let storage = storage.read().await;
        for ((namespace, head), needed) in members.into_iter().zip(commit.needs_body) {
            if cancel.is_cancelled() {
                return errors;
            }
            if !needed {
                continue;
            }
            let revision = head.revision().expect("body needs a selected revision");
            match storage.evidence(namespace, &head).await.with_context(|| {
                format!(
                    "read selected artifact {revision} for {namespace}/{}",
                    head.id
                )
            }) {
                Ok(Some(evidence)) => bodies.push(DocumentBody {
                    result_revision: revision.to_string(),
                    document_id: head.id,
                    content: evidence.text,
                    collection_id: namespace.to_string(),
                }),
                Ok(None) => errors.push(anyhow::anyhow!(
                    "complete selected artifact {revision} for {namespace}/{} has no evidence",
                    head.id
                )),
                Err(error) => errors.push(error),
            }
        }
    }
    if !bodies.is_empty() && !cancel.is_cancelled() {
        match index_worker.index_bodies(bodies).await {
            Ok(changed_collections) => {
                if let Some(progress) = progress {
                    for collection in changed_collections {
                        progress.catalog_changed(&collection).await;
                    }
                }
            }
            Err(error) => errors.push(error.context("commit catalog evidence")),
        }
    }
    errors
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use milli::update::IndexerConfig;
    use milli::Index;
    use tokio::sync::mpsc;
    use tokio::task::JoinHandle;
    use tokio::time::timeout;

    use crate::research::{DocumentStatus, DocumentSummary, Research};
    use crate::storage::{doc_key, selection_key, SelectionRecord};
    use crate::{search, AppEvent, Diagnostics, Extraction, PipelineProgress};

    use super::*;

    const DEADLINE: Duration = Duration::from_secs(10);

    struct Fixture {
        dir: tempfile::TempDir,
        storage: Arc<RwLock<Storage>>,
        namespace: NamespaceId,
        index: Arc<Index>,
        writer: IndexWorkerHandle,
        progress: ProgressTracker,
        queue: IndexQueue,
        cancel: CancellationToken,
        events: mpsc::UnboundedReceiver<AppEvent>,
    }

    impl Fixture {
        async fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let storage = Storage::open(&dir.path().join("iroh")).await.unwrap();
            let (namespace, _) = storage.create_collection("Reconciliation").await.unwrap();
            let storage = Arc::new(RwLock::new(storage));
            let index = Arc::new(search::open_index(&dir.path().join("search")).unwrap());
            let writer = search::spawn_index_worker(index.clone(), IndexerConfig::default());
            let cancel = CancellationToken::new();
            let (tx, events) = mpsc::unbounded_channel();
            let progress = ProgressTracker::new(tx, cancel.child_token());
            let queue = IndexQueue::new(progress.clone());
            Self {
                dir,
                storage,
                namespace,
                index,
                writer,
                progress,
                queue,
                cancel,
                events,
            }
        }

        async fn publish(&self, namespace: NamespaceId) -> (String, String) {
            self.publish_file(namespace, "source.txt", "original evidence")
                .await
        }

        async fn publish_file(
            &self,
            namespace: NamespaceId,
            filename: &str,
            body: &str,
        ) -> (String, String) {
            let path = self.dir.path().join(filename);
            std::fs::write(&path, filename).unwrap();
            let storage = self.storage.read().await;
            let prepared = storage.prepare_import(namespace, &path).await.unwrap();
            let published = storage
                .publish_import(namespace, prepared, extraction(body))
                .await
                .unwrap();
            let revision = published.document.revision().unwrap().to_owned();
            (published.document.id, revision)
        }

        async fn is_active(&self, namespace: NamespaceId) -> bool {
            self.progress
                .get(&namespace.to_string())
                .await
                .unwrap()
                .is_active()
        }

        async fn wait_idle(&mut self, namespace: NamespaceId) -> PipelineProgress {
            self.wait_progress(namespace, |progress| !progress.is_active())
                .await
        }

        async fn wait_progress(
            &mut self,
            namespace: NamespaceId,
            matches: impl Fn(&PipelineProgress) -> bool,
        ) -> PipelineProgress {
            let collection = namespace.to_string();
            timeout(DEADLINE, async {
                loop {
                    if let AppEvent::Progress(progress) = self.events.recv().await.unwrap() {
                        if progress.collection_id == collection && matches(&progress) {
                            return progress;
                        }
                    }
                }
            })
            .await
            .expect("expected reconciliation progress")
        }

        fn row(&self, id: &str) -> Option<serde_json::Map<String, serde_json::Value>> {
            let txn = self.index.read_txn().unwrap();
            let key = search::document_external_id(&self.namespace.to_string(), id);
            let internal = self
                .index
                .external_documents_ids()
                .get(&txn, &key)
                .unwrap()?;
            search::get_document(&self.index, &txn, internal).unwrap()
        }

        fn indexed_revision(&self, id: &str) -> Option<String> {
            let row = self.row(id)?;
            row.get("result_revision")
                .map(|revision| revision.as_str().unwrap().to_string())
        }

        fn research(&self) -> Research {
            Research::new(self.index.clone(), self.storage.clone())
        }

        async fn set_selection(&self, id: &str, revision: &str) {
            let storage = self.storage.read().await;
            let doc = storage.docs().open(self.namespace).await.unwrap().unwrap();
            doc.set_bytes(
                storage.author_id(),
                selection_key(id),
                serde_json::to_vec(&SelectionRecord {
                    root: revision.to_string(),
                    mime: "text/plain".to_string(),
                })
                .unwrap(),
            )
            .await
            .unwrap();
            doc.close().await.unwrap();
        }

        async fn discover_unnamed_member(&self) -> String {
            let storage = self.storage.read().await;
            let doc = storage.docs().open(self.namespace).await.unwrap().unwrap();
            let id = iroh_blobs::Hash::new(b"unknown-source").to_hex();
            doc.set_hash(
                storage.author_id(),
                doc_key(&id),
                iroh_blobs::Hash::new(b"not here yet"),
                12,
            )
            .await
            .unwrap();
            doc.close().await.unwrap();
            id
        }

        fn start(&self) -> JoinHandle<()> {
            spawn_index_worker(
                self.queue.clone(),
                self.storage.clone(),
                self.writer.clone(),
                Arc::default(),
                self.progress.clone(),
                self.cancel.child_token(),
            )
        }

        async fn stop(self, worker: JoinHandle<()>) {
            self.cancel.cancel();
            timeout(DEADLINE, worker).await.unwrap().unwrap();
            self.progress.shutdown().await.unwrap();
            self.writer.shutdown().await.unwrap();
            self.storage.read().await.shutdown().await.unwrap();
        }
    }

    fn extraction(text: &str) -> Extraction {
        Extraction {
            parser: Default::default(),
            mime: "text/plain".to_string(),
            text: text.to_string(),
            figures: Vec::new(),
            diagnostics: Diagnostics::default(),
        }
    }

    #[tokio::test]
    async fn metadata_and_eviction_commits_refresh_the_listing_while_busy() {
        let mut test = Fixture::new().await;
        let id = test.discover_unnamed_member().await;
        let namespace = test.namespace;
        let collection = namespace.to_string();
        let worker = test.start();
        // Keep the pipeline busy independently of the reconciliation job.
        test.progress.add_background(&collection).await;
        test.queue.enqueue(namespace, id.clone()).await;
        let metadata = test
            .wait_progress(namespace, |p| p.listing_revision > 0)
            .await;
        assert!(metadata.is_active());
        let page =
            search::catalog_window(&test.index, &collection, false, "", 0, 10, None).unwrap();
        assert_eq!(page.total, 1);
        assert_eq!(page.documents[0].id, id);
        assert_eq!(page.documents[0].status, DocumentStatus::WaitingForContent);

        test.queue.enqueue(namespace, id.clone()).await;
        test.progress.finish_background(&collection).await;
        let idle = test.wait_idle(namespace).await;
        assert_eq!(idle.listing_revision, metadata.listing_revision);

        {
            let storage = test.storage.read().await;
            let doc = storage.docs().open(namespace).await.unwrap().unwrap();
            doc.del(storage.author_id(), doc_key(&id)).await.unwrap();
            doc.close().await.unwrap();
        }
        test.progress.add_background(&collection).await;
        test.queue.enqueue(namespace, id.clone()).await;
        let eviction = test
            .wait_progress(namespace, |p| p.listing_revision > idle.listing_revision)
            .await;
        assert!(eviction.is_active());
        let page =
            search::catalog_window(&test.index, &collection, false, "", 0, 10, None).unwrap();
        assert_eq!(page.total, 0);

        test.queue.enqueue(namespace, id).await;
        test.progress.finish_background(&collection).await;
        let idle = test.wait_idle(namespace).await;
        assert_eq!(idle.listing_revision, eviction.listing_revision);
        test.stop(worker).await;
    }

    #[tokio::test]
    async fn evidence_commit_refreshes_coverage_while_busy() {
        let mut test = Fixture::new().await;
        let (id, revision) = test.publish(test.namespace).await;
        let namespace = test.namespace;
        let collection = namespace.to_string();
        let summary = test
            .research()
            .document(namespace, &id)
            .await
            .unwrap()
            .unwrap();
        // Start with committed metadata but no indexed evidence, as after a
        // local action that enqueues a follow-up for the selected body.
        test.writer
            .write_catalog(vec![CatalogDocument {
                collection_id: collection.clone(),
                summary,
                selected_revision: Some(revision),
            }])
            .await
            .unwrap();
        let page =
            search::catalog_window(&test.index, &collection, false, "", 0, 10, None).unwrap();
        assert_eq!(page.documents[0].partially_indexed, None);

        let worker = test.start();
        test.progress.add_background(&collection).await;
        test.queue.enqueue(namespace, id).await;
        let coverage = test
            .wait_progress(namespace, |p| p.listing_revision > 0)
            .await;
        assert!(coverage.is_active());
        let page =
            search::catalog_window(&test.index, &collection, false, "", 0, 10, None).unwrap();
        assert_eq!(page.documents[0].partially_indexed, Some(false));
        test.progress.finish_background(&collection).await;
        test.wait_idle(namespace).await;
        test.stop(worker).await;
    }

    #[tokio::test]
    async fn unavailable_replacement_keeps_catalog_but_removes_stale_research_coverage() {
        let mut test = Fixture::new().await;
        let (id, original) = test.publish(test.namespace).await;
        let worker = test.start();
        test.queue.enqueue(test.namespace, id.clone()).await;
        test.wait_idle(test.namespace).await;
        let research = test.research();
        assert_eq!(
            research
                .search(test.namespace, "evidence", 1)
                .await
                .unwrap()
                .hits
                .len(),
            1
        );
        assert_eq!(
            research
                .document(test.namespace, &id)
                .await
                .unwrap()
                .unwrap()
                .partially_indexed,
            Some(false)
        );

        let missing = iroh_blobs::Hash::new(b"unavailable extraction").to_hex();
        test.set_selection(&id, &missing).await;
        // Live checks still protect readers while reconciliation is behind iroh.
        assert!(research
            .search(test.namespace, "evidence", 1)
            .await
            .unwrap()
            .hits
            .is_empty());
        assert_eq!(
            research
                .document(test.namespace, &id)
                .await
                .unwrap()
                .unwrap()
                .partially_indexed,
            None
        );

        test.queue.enqueue(test.namespace, id.clone()).await;
        test.wait_idle(test.namespace).await;
        let row = test.row(&id).unwrap();
        let summary: DocumentSummary = serde_json::from_value(row["summary"].clone()).unwrap();
        assert_eq!(summary.status, DocumentStatus::WaitingForEvidence);
        assert_eq!(summary.name.as_deref(), Some("source.txt"));
        assert_eq!(row["selected_revision"], missing);
        assert_eq!(row["research_ready"], false);
        assert!(!row.contains_key("content"));
        assert_eq!(
            research
                .search(test.namespace, "source", 1)
                .await
                .unwrap()
                .total_hits,
            0
        );

        test.storage
            .read()
            .await
            .select_extraction(test.namespace, &id, &original)
            .await
            .unwrap();
        test.queue.enqueue(test.namespace, id.clone()).await;
        test.wait_idle(test.namespace).await;
        assert_eq!(test.indexed_revision(&id), Some(original));
        test.stop(worker).await;
    }

    #[tokio::test]
    async fn trash_and_restore_keep_current_body_but_only_active_rows_rank() {
        let mut test = Fixture::new().await;
        let (id, revision) = test.publish(test.namespace).await;
        let (other, _) = test
            .publish_file(test.namespace, "second.txt", "original too")
            .await;
        let worker = test.start();
        test.queue.enqueue(test.namespace, id.clone()).await;
        test.queue.enqueue(test.namespace, other.clone()).await;
        test.wait_idle(test.namespace).await;
        assert_eq!(test.indexed_revision(&id), Some(revision.clone()));

        test.storage
            .read()
            .await
            .trash_document(test.namespace, &id)
            .await
            .unwrap();
        test.queue.enqueue(test.namespace, id.clone()).await;
        test.wait_idle(test.namespace).await;
        let row = test.row(&id).unwrap();
        assert_eq!(row["visible"], false);
        assert_eq!(row["named"], true);
        assert_eq!(row["research_ready"], false);
        assert_eq!(row["content"], "original evidence");
        let result = test
            .research()
            .search(test.namespace, "original", 1)
            .await
            .unwrap();
        assert_eq!(result.total_hits, 1);
        assert_eq!(result.hits[0].document_id, other);
        assert!(
            !search::get_collection_terms(&test.index, &test.namespace.to_string(), 30)
                .unwrap()
                .iter()
                .any(|term| term.term == "evidence")
        );

        test.storage
            .read()
            .await
            .restore_document(test.namespace, &id)
            .await
            .unwrap();
        test.queue.enqueue(test.namespace, id.clone()).await;
        test.wait_idle(test.namespace).await;
        assert_eq!(test.indexed_revision(&id), Some(revision));
        assert_eq!(test.row(&id).unwrap()["research_ready"], true);
        assert_eq!(
            test.research()
                .search(test.namespace, "evidence", 1)
                .await
                .unwrap()
                .total_hits,
            1
        );
        test.stop(worker).await;
    }

    #[tokio::test]
    async fn rebuild_includes_unnamed_and_trashed_members_until_membership_disappears() {
        let mut test = Fixture::new().await;
        let (active, revision) = test.publish(test.namespace).await;
        let (trashed, _) = test
            .publish_file(test.namespace, "trash.txt", "trashed body")
            .await;
        test.storage
            .read()
            .await
            .trash_document(test.namespace, &trashed)
            .await
            .unwrap();
        let unknown = test.discover_unnamed_member().await;
        rebuild_documents(&test.storage, &test.writer)
            .await
            .unwrap();

        assert_eq!(test.indexed_revision(&active), Some(revision));
        let row = test.row(&trashed).unwrap();
        assert_eq!(row["document_name"], "trash.txt");
        assert_eq!(row["visible"], false);
        assert!(!row.contains_key("content"));
        let row = test.row(&unknown).unwrap();
        let summary: DocumentSummary = serde_json::from_value(row["summary"].clone()).unwrap();
        assert_eq!(row["visible"], true);
        assert_eq!(row["named"], false);
        assert_eq!(row["research_ready"], false);
        assert!(!row.contains_key("document_name"));
        assert_eq!(summary.status, DocumentStatus::WaitingForContent);
        assert_eq!(summary.name, None);
        assert_eq!(summary.membership, None);

        {
            let storage = test.storage.read().await;
            let doc = storage.docs().open(test.namespace).await.unwrap().unwrap();
            doc.del(storage.author_id(), doc_key(&unknown))
                .await
                .unwrap();
            doc.close().await.unwrap();
        }
        let worker = test.start();
        test.queue.enqueue(test.namespace, unknown.clone()).await;
        test.wait_idle(test.namespace).await;
        assert!(test.row(&unknown).is_none());
        assert!(test.row(&active).is_some());
        assert!(test.row(&trashed).is_some());
        test.stop(worker).await;
    }

    #[tokio::test]
    async fn rebuild_returns_evidence_errors_without_rolling_back_catalog() {
        let test = Fixture::new().await;
        let (active, _) = test.publish(test.namespace).await;
        let (other, wrong_source_root) = test
            .publish_file(test.namespace, "other.txt", "valid body")
            .await;
        test.set_selection(&active, &wrong_source_root).await;
        let error = rebuild_documents(&test.storage, &test.writer)
            .await
            .unwrap_err();
        assert!(format!("{error:#}").contains("belongs to"));
        let row = test.row(&active).unwrap();
        assert_eq!(row["document_name"], "source.txt");
        assert_eq!(row["research_ready"], false);
        assert!(!row.contains_key("result_revision"));
        assert_eq!(test.indexed_revision(&other), Some(wrong_source_root));
        let worker = test.start();
        test.stop(worker).await;
    }

    #[tokio::test]
    async fn collection_close_settles_pending_even_with_unrelated_work_ahead() {
        let mut test = Fixture::new().await;
        let (id, revision) = test.publish(test.namespace).await;
        let unrelated = NamespaceId::from([1u8; 32]);
        test.queue.enqueue(unrelated, id.clone()).await;
        test.queue.enqueue(test.namespace, id.clone()).await;
        let queue = test.queue.clone();
        let close = queue.close_collection(test.namespace);
        tokio::pin!(close);
        assert!(futures::poll!(&mut close).is_pending());

        // The unrelated job cannot read storage. Closing must still be able
        // to discard the target job without waiting for the unrelated one.
        let storage = test.storage.write().await;
        let worker = test.start();
        timeout(DEADLINE, close).await.unwrap();
        drop(storage);
        test.wait_idle(test.namespace).await;
        test.queue.enqueue(test.namespace, id.clone()).await;
        assert!(!test.is_active(test.namespace).await);
        assert_eq!(test.indexed_revision(&id), None);

        test.queue.open_collection(test.namespace).await;
        test.queue.enqueue(test.namespace, id.clone()).await;
        test.wait_idle(test.namespace).await;
        assert_eq!(test.indexed_revision(&id), Some(revision));
        test.stop(worker).await;
    }

    #[tokio::test]
    async fn shutdown_discards_pending_jobs_and_balances_progress() {
        let test = Fixture::new().await;
        let (id, _) = test.publish(test.namespace).await;
        test.queue.enqueue(test.namespace, id.clone()).await;
        assert!(test.is_active(test.namespace).await);
        test.cancel.cancel();
        let worker = test.start();
        timeout(DEADLINE, worker).await.unwrap().unwrap();
        test.queue.enqueue(test.namespace, id.clone()).await;
        assert!(!test.is_active(test.namespace).await);
        assert_eq!(test.indexed_revision(&id), None);
        test.progress.shutdown().await.unwrap();
        test.writer.shutdown().await.unwrap();
        test.storage.read().await.shutdown().await.unwrap();
    }
}
