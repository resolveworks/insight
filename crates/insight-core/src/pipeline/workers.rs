//! Batched reconciliation of the disposable search index.

use std::collections::HashMap;
use std::sync::Arc;

use iroh_docs::NamespaceId;
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

use crate::research::summary_of;
use crate::search::{self, CatalogDocument, DocumentBody, SearchIndex};
use crate::storage::{DocumentHead, ResultState, Storage};

use super::coverage::Outcome;
use super::index_queue::IndexQueue;
use super::progress::ProgressTracker;

// A single oversized extraction still goes through intact.
const INDEX_BATCH: usize = 20;
const BODY_BATCH_BYTES: usize = 16 * 1024 * 1024;

/// Start the sole consumer. Each batch reads current winners inside the same
/// lane as the immediate membership updates. A later change gets another turn.
pub fn spawn_index_reconciler(
    queue: IndexQueue,
    storage: Arc<Storage>,
    search_index: SearchIndex,
    index_lane: Arc<Mutex<()>>,
    progress: ProgressTracker,
    cancel: CancellationToken,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        while let Some(jobs) = queue.recv_batch(INDEX_BATCH, &cancel).await {
            let _lane = index_lane.lock().await;
            let mut groups = HashMap::<_, Vec<_>>::new();
            for job in &jobs {
                groups
                    .entry(job.namespace_id)
                    .or_default()
                    .push(job.document_id.as_str());
            }
            for (namespace, ids) in groups {
                reconcile(&storage, &search_index, &progress, namespace, &ids, None).await;
            }
        }
        queue.shutdown().await;
    })
}

/// For a local membership action, commit the visible row now but hand off
/// any required body to the queue. Otherwise settle both stages here.
pub(super) async fn reconcile(
    storage: &Storage,
    search_index: &SearchIndex,
    progress: &ProgressTracker,
    namespace: NamespaceId,
    ids: &[&str],
    defer: Option<&IndexQueue>,
) {
    let collection = namespace.to_string();
    let mut work = vec![ids];
    while let Some(batch) = work.pop() {
        let mut outcomes = vec![Outcome::CatalogFailed; batch.len()];
        let result = project(
            storage,
            search_index,
            progress,
            namespace,
            batch,
            &mut outcomes,
            defer.is_some(),
        )
        .await;
        if let Err(error) = &result {
            // A rejected input aborts its entire milli transaction. Split only
            // document errors, never fan out a disk or writer failure.
            if batch.len() > 1 && search::document_error(error) {
                let (left, right) = batch.split_at(batch.len() / 2);
                work.extend([right, left]);
                continue;
            }
        }
        if defer.is_none() && outcomes.iter().any(|o| o.failed()) {
            // One fresh observation after a failed attempt. Never run a
            // self-reenqueuing job when the failure persists.
            let retry: Vec<_> = batch
                .iter()
                .zip(&outcomes)
                .filter_map(|(&id, o)| o.failed().then_some(id))
                .collect();
            let mut retried = vec![Outcome::CatalogFailed; retry.len()];
            let _ = project(
                storage,
                search_index,
                progress,
                namespace,
                &retry,
                &mut retried,
                false,
            )
            .await;
            for (old, new) in outcomes.iter_mut().filter(|o| o.failed()).zip(retried) {
                *old = new;
            }
        }
        if outcomes.iter().any(|o| o.failed()) {
            log::error!("Search reconciliation incomplete");
        }
        for (&id, outcome) in batch.iter().zip(outcomes) {
            if let Some(queue) = defer {
                if outcome.failed() || outcome == Outcome::NeedsBody {
                    queue.enqueue(namespace, id.to_owned()).await;
                }
            }
            progress.finish_index(&collection, id, outcome).await;
        }
    }
}

/// Outcomes start unverified. Only a successful catalog commit can advance
/// them; an evidence failure cannot undo that commit or hide other members.
async fn project(
    storage: &Storage,
    search_index: &SearchIndex,
    progress: &ProgressTracker,
    namespace: NamespaceId,
    ids: &[&str],
    outcomes: &mut [Outcome],
    defer: bool,
) -> anyhow::Result<()> {
    let collection = namespace.to_string();
    let mut members = Vec::new();
    let mut catalog = Vec::new();
    let mut absent = Vec::new();
    for (i, head) in storage
        .document_heads_for(namespace, ids)
        .await?
        .into_iter()
        .enumerate()
    {
        match head {
            Ok(Some(head)) => {
                let (row, outcome) = catalog_document(storage, namespace, &head).await;
                catalog.push(row);
                members.push((i, head, outcome));
            }
            Ok(None) => absent.push(i),
            Err(_) => {} // A read error is not proof of absence.
        }
    }
    if !absent.is_empty() {
        let remove = absent.iter().map(|&i| ids[i].to_owned()).collect();
        if let Ok(changed) = search_index
            .delete_documents(collection.clone(), remove)
            .await
        {
            if changed {
                progress.catalog_changed(&collection).await;
            }
            for i in absent {
                outcomes[i] = Outcome::Current;
            }
        }
    }
    if members.is_empty() {
        return Ok(());
    }
    let commit = search_index.write_catalog(catalog).await?;
    if !commit.changed_collections.is_empty() {
        progress.catalog_changed(&collection).await;
    }
    let mut searchable = Vec::new();
    for ((i, head, state), needs_body) in members.iter().zip(commit.needs_body) {
        if *state != Outcome::Current || !head.is_active() {
            outcomes[*i] = *state;
        } else if needs_body && defer {
            outcomes[*i] = Outcome::NeedsBody;
        } else {
            outcomes[*i] = Outcome::EvidenceFailed;
            searchable.push((*i, head, needs_body));
        }
    }
    if searchable.is_empty() {
        return Ok(());
    }
    // A failed write does not invalidate bodies from previous transactions.
    // Confirm coverage even on error so only missing bodies need a retry.
    let write = write_bodies(
        storage,
        search_index,
        progress,
        namespace,
        &collection,
        searchable
            .iter()
            .filter_map(|&(_, head, needed)| needed.then_some(head)),
    )
    .await;
    // Read only revision and coverage flags, for both reused and new bodies.
    let indexed = search::extractions_index_coverage(
        search_index.reader().expect("successful catalog commit"),
        &collection,
        searchable.iter().map(|(_, head, _)| {
            (
                head.id.as_str(),
                head.revision().expect("readable selection"),
            )
        }),
    )?;
    for (i, head, _) in searchable {
        if let Some(partial) = indexed.get(&head.id) {
            outcomes[i] = if *partial {
                Outcome::Partial
            } else {
                Outcome::Current
            };
        }
    }
    write
}

async fn write_bodies<'a>(
    storage: &Storage,
    search_index: &SearchIndex,
    progress: &ProgressTracker,
    namespace: NamespaceId,
    collection: &str,
    heads: impl Iterator<Item = &'a DocumentHead>,
) -> anyhow::Result<()> {
    let mut bodies = Vec::new();
    let mut size = 0;
    for head in heads {
        let Ok(Some(evidence)) = storage.evidence(namespace, head).await else {
            continue;
        };
        size += evidence.text.len();
        bodies.push(DocumentBody {
            result_revision: head.revision().expect("readable selection").to_owned(),
            document_id: head.id.clone(),
            content: evidence.text,
            collection_id: collection.to_owned(),
        });
        if size >= BODY_BATCH_BYTES {
            search_index
                .index_bodies(std::mem::take(&mut bodies))
                .await?;
            progress.catalog_changed(collection).await;
            size = 0;
        }
    }
    if !bodies.is_empty() {
        search_index.index_bodies(bodies).await?;
        progress.catalog_changed(collection).await;
    }
    Ok(())
}

async fn catalog_document(
    storage: &Storage,
    namespace: NamespaceId,
    head: &DocumentHead,
) -> (CatalogDocument, Outcome) {
    let selected = match &head.result {
        ResultState::Ready { revision, .. } => Some(revision.as_str()),
        _ => None,
    };
    let complete = match selected.filter(|_| head.record.is_some()) {
        Some(revision) => storage.artifact_complete(revision).await,
        None => Ok(false),
    };
    let outcome = if head.record.is_none() {
        Outcome::Unnamed
    } else if complete.is_err() {
        Outcome::EvidenceFailed
    } else if head.is_active() && matches!(complete, Ok(false)) {
        Outcome::Waiting
    } else {
        Outcome::Current
    };
    (
        CatalogDocument {
            collection_id: namespace.to_string(),
            summary: summary_of(head, matches!(complete, Ok(true)), None),
            selected_revision: selected.map(str::to_owned),
        },
        outcome,
    )
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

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
        storage: Arc<Storage>,
        namespace: NamespaceId,
        index: Arc<Index>,
        search_index: SearchIndex,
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
            let storage = Arc::new(storage);
            let index = search::open_index(&dir.path().join("search")).unwrap();
            let search_index = SearchIndex::new(index);
            let index = search_index.reader().unwrap().clone();
            let cancel = CancellationToken::new();
            let (tx, events) = mpsc::unbounded_channel();
            let progress = ProgressTracker::new(tx, cancel.child_token());
            let queue = IndexQueue::new(progress.clone());
            Self {
                dir,
                storage,
                namespace,
                index,
                search_index,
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
            let storage = &self.storage;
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
            let storage = &self.storage;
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
            let storage = &self.storage;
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
            spawn_index_reconciler(
                self.queue.clone(),
                self.storage.clone(),
                self.search_index.clone(),
                Arc::default(),
                self.progress.clone(),
                self.cancel.child_token(),
            )
        }

        async fn stop(self, worker: JoinHandle<()>) {
            self.cancel.cancel();
            timeout(DEADLINE, worker).await.unwrap().unwrap();
            self.progress.shutdown().await.unwrap();
            self.storage.shutdown().await.unwrap();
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
            let storage = &test.storage;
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
        test.search_index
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
    async fn reconciliation_includes_unnamed_and_trashed_members_until_membership_disappears() {
        let mut test = Fixture::new().await;
        let (active, revision) = test.publish(test.namespace).await;
        let (trashed, _) = test
            .publish_file(test.namespace, "trash.txt", "trashed body")
            .await;
        test.storage
            .trash_document(test.namespace, &trashed)
            .await
            .unwrap();
        let unknown = test.discover_unnamed_member().await;
        for id in [&active, &trashed, &unknown] {
            test.queue.enqueue(test.namespace, id.clone()).await;
        }
        let worker = test.start();
        let progress = test.wait_idle(test.namespace).await;
        assert_eq!(progress.search.unnamed, 1);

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
            let storage = &test.storage;
            let doc = storage.docs().open(test.namespace).await.unwrap().unwrap();
            doc.del(storage.author_id(), doc_key(&unknown))
                .await
                .unwrap();
            doc.close().await.unwrap();
        }
        test.queue.enqueue(test.namespace, unknown.clone()).await;
        test.wait_idle(test.namespace).await;
        assert!(test.row(&unknown).is_none());
        assert!(test.row(&active).is_some());
        assert!(test.row(&trashed).is_some());
        test.stop(worker).await;
    }

    #[tokio::test]
    async fn evidence_errors_leave_catalog_and_other_documents_searchable() {
        let mut test = Fixture::new().await;
        let (active, _) = test.publish(test.namespace).await;
        let (other, wrong_source_root) = test
            .publish_file(test.namespace, "other.txt", "valid body")
            .await;
        test.set_selection(&active, &wrong_source_root).await;
        test.queue.enqueue(test.namespace, active.clone()).await;
        test.queue.enqueue(test.namespace, other.clone()).await;
        let worker = test.start();
        let progress = test.wait_idle(test.namespace).await;
        assert_eq!(progress.search.catalog, crate::pipeline::SearchState::Ready);
        assert_eq!(
            progress.search.evidence,
            crate::pipeline::SearchState::Incomplete
        );
        let row = test.row(&active).unwrap();
        assert_eq!(row["document_name"], "source.txt");
        assert_eq!(row["research_ready"], false);
        assert!(!row.contains_key("result_revision"));
        assert_eq!(test.indexed_revision(&other), Some(wrong_source_root));
        test.stop(worker).await;
    }

    #[tokio::test]
    async fn collection_close_settles_pending_even_with_unrelated_work_ahead() {
        let mut test = Fixture::new().await;
        let (id, revision) = test.publish(test.namespace).await;
        let (unrelated, _) = test.storage.create_collection("Unrelated").await.unwrap();
        let (other, _) = test
            .publish_file(unrelated, "unrelated.txt", "unrelated evidence")
            .await;
        test.queue.enqueue(unrelated, other.clone()).await;
        test.queue.enqueue(test.namespace, id.clone()).await;
        let queue = test.queue.clone();
        let close = queue.close_collection(test.namespace);
        tokio::pin!(close);
        assert!(futures::poll!(&mut close).is_pending());

        // The unrelated job cannot commit while this LMDB writer is held.
        // Closing must discard the target job without waiting for that commit.
        let index = test.index.clone();
        let writer_gate = index.write_txn().unwrap();
        let worker = test.start();
        timeout(DEADLINE, close).await.unwrap();
        assert!(test.is_active(unrelated).await);
        drop(writer_gate);
        test.wait_idle(test.namespace).await;
        test.queue.enqueue(test.namespace, id.clone()).await;
        assert!(!test.is_active(test.namespace).await);
        assert_eq!(test.indexed_revision(&id), None);
        test.wait_idle(unrelated).await;
        assert_eq!(
            search::indexed_document_ids(&test.index, &unrelated.to_string()).unwrap(),
            [other].into_iter().collect()
        );

        test.queue.open_collection(test.namespace).await;
        test.queue.enqueue(test.namespace, id.clone()).await;
        test.wait_idle(test.namespace).await;
        assert_eq!(test.indexed_revision(&id), Some(revision));
        test.stop(worker).await;
    }

    #[tokio::test]
    async fn abrupt_cancellation_discards_pending_jobs_and_balances_progress() {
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
        test.storage.shutdown().await.unwrap();
    }
}
