//! Batched reconciliation of the disposable search index.

use std::collections::HashMap;
use std::sync::Arc;

use tokio::sync::{Mutex, RwLock};
use tokio_util::sync::CancellationToken;

use crate::search::{document_external_id, DocumentToIndex, IndexWorkerHandle};
use crate::storage::{DocumentHead, ResultState, Storage};

use super::index_queue::IndexQueue;
use super::progress::ProgressTracker;
use super::types::IndexJob;

// TEMPORARY: drop this module and re-export when merging the catalog worker.
mod rebuild_current_schema;
pub(super) use rebuild_current_schema::rebuild_documents;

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
    let mut documents = Vec::new();
    let mut upserts = Vec::new();
    let mut evictions: HashMap<String, Vec<IndexJob>> = HashMap::new();
    for job in jobs {
        if cancel.is_cancelled() {
            finish(progress, job, None).await;
            continue;
        }
        match reconcile_document(storage, index_worker, &job).await {
            Ok(Prepared::Evict) => evictions
                .entry(job.namespace_id.to_string())
                .or_default()
                .push(job),
            Ok(Prepared::Upsert(document)) => {
                documents.push(document);
                upserts.push(job);
            }
            Ok(Prepared::Unchanged) => finish(progress, job, None).await,
            Err(error) => finish(progress, job, Some(&error)).await,
        }
    }

    if !upserts.is_empty() {
        // This result covers a single transaction, not any of the evictions.
        let error = if cancel.is_cancelled() {
            None
        } else {
            index_worker.index_documents(documents).await.err()
        };
        for job in upserts {
            finish(progress, job, error.as_ref()).await;
        }
    }
    for (collection, jobs) in evictions {
        let error = if cancel.is_cancelled() {
            None
        } else {
            let ids = jobs.iter().map(|job| job.document_id.clone()).collect();
            index_worker.delete_documents(collection, ids).await.err()
        };
        for job in jobs {
            finish(progress, job, error.as_ref()).await;
        }
    }
}

async fn finish(progress: &ProgressTracker, job: IndexJob, error: Option<&anyhow::Error>) {
    let collection = job.namespace_id.to_string();
    if let Some(error) = error {
        tracing::error!(%collection, document = %job.document_id, error = %format_args!("{error:#}"), "Index reconciliation failed");
    }
    progress.finish_background(&collection).await;
}

enum Prepared {
    Evict,
    Unchanged,
    Upsert(DocumentToIndex),
}

async fn active_selected_head(
    storage: &Storage,
    job: &IndexJob,
) -> anyhow::Result<Option<DocumentHead>> {
    let head = storage
        .document_head(job.namespace_id, &job.document_id)
        .await?;
    Ok(head.filter(|head| head.is_active() && matches!(head.result, ResultState::Ready { .. })))
}

async fn reconcile_document(
    storage: &RwLock<Storage>,
    index_worker: &IndexWorkerHandle,
    job: &IndexJob,
) -> anyhow::Result<Prepared> {
    let namespace = job.namespace_id;
    let collection = namespace.to_string();
    let storage = storage.read().await;
    let Some(head) = active_selected_head(&storage, job).await? else {
        return Ok(Prepared::Evict);
    };
    let revision = head
        .revision()
        .expect("active selected head has a revision");
    let record = head.record.as_ref().expect("active head has a record");
    if !storage.artifact_complete(revision).await? {
        return Ok(Prepared::Evict);
    }
    if index_worker
        .indexed_identity(&collection, &head.id)
        .await?
        .is_some_and(|(indexed_revision, name)| indexed_revision == revision && name == record.name)
    {
        return Ok(Prepared::Unchanged);
    }
    let evidence = storage
        .evidence(namespace, &head)
        .await?
        .ok_or_else(|| anyhow::anyhow!("complete selected artifact {revision} has no evidence"))?;
    Ok(Prepared::Upsert(DocumentToIndex {
        id: document_external_id(&collection, &head.id),
        document_id: head.id.clone(),
        document_name: record.name.clone(),
        content: evidence.text,
        result_revision: revision.to_string(),
        collection_id: collection,
    }))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use iroh_docs::NamespaceId;
    use milli::update::IndexerConfig;
    use milli::Index;
    use tokio::sync::{mpsc, oneshot};
    use tokio::task::JoinHandle;
    use tokio::time::timeout;

    use crate::{search, AppEvent, Diagnostics, Extraction};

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
            let path = self.dir.path().join("source.txt");
            std::fs::write(&path, "original bytes").unwrap();
            let storage = self.storage.read().await;
            let prepared = storage.prepare_import(namespace, &path).await.unwrap();
            let published = storage
                .publish_import(namespace, prepared, extraction("original evidence"))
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

        async fn wait_idle(&mut self, namespace: NamespaceId) {
            let collection = namespace.to_string();
            timeout(DEADLINE, async {
                loop {
                    if let AppEvent::Progress(progress) = self.events.recv().await.unwrap() {
                        if progress.collection_id == collection && !progress.is_active() {
                            break;
                        }
                    }
                }
            })
            .await
            .expect("index reconciliation did not finish");
        }

        async fn indexed_revision(&self, id: &str) -> Option<String> {
            self.writer
                .indexed_identity(&self.namespace.to_string(), id)
                .await
                .unwrap()
                .map(|(revision, _)| revision)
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
    async fn a_selection_changed_during_a_write_is_indexed_by_a_follow_up() {
        let mut test = Fixture::new().await;
        let (id, _) = test.publish(test.namespace).await;
        let second = test
            .storage
            .read()
            .await
            .publish_extraction(test.namespace, &id, extraction("replacement evidence"))
            .await
            .unwrap();

        // An already searchable document in a different collection goes idle
        // without waiting for the batch to write any changes.
        let (other, _) = test
            .storage
            .read()
            .await
            .create_collection("Already indexed")
            .await
            .unwrap();
        let (other_id, other_revision) = test.publish(other).await;
        let other_collection = other.to_string();
        test.writer
            .index_documents(vec![DocumentToIndex {
                id: document_external_id(&other_collection, &other_id),
                document_id: other_id.clone(),
                document_name: "source.txt".to_string(),
                content: "original evidence".to_string(),
                result_revision: other_revision.clone(),
                collection_id: other_collection,
            }])
            .await
            .unwrap();

        // Hold the real LMDB writer so reconciliation can observe the first
        // selection, but cannot commit it yet. Readers are not blocked.
        let (locked_tx, locked_rx) = oneshot::channel();
        let (release_tx, release_rx) = oneshot::channel::<()>();
        let index = test.index.clone();
        let blocker = tokio::task::spawn_blocking(move || {
            let _txn = index.write_txn().unwrap();
            locked_tx.send(()).unwrap();
            let _ = release_rx.blocking_recv();
        });
        timeout(DEADLINE, locked_rx).await.unwrap().unwrap();

        test.queue.enqueue(test.namespace, id.clone()).await;
        test.queue.enqueue(other, other_id).await;
        let worker = test.start();
        test.wait_idle(other).await;
        assert!(test.is_active(test.namespace).await);

        test.storage
            .read()
            .await
            .select_extraction(test.namespace, &id, &second)
            .await
            .unwrap();
        test.queue.enqueue(test.namespace, id.clone()).await;
        release_tx.send(()).unwrap();
        blocker.await.unwrap();

        test.wait_idle(test.namespace).await;
        assert_eq!(test.indexed_revision(&id).await, Some(second));
        test.stop(worker).await;
    }

    #[tokio::test]
    async fn reconciliation_evicts_the_search_record_of_a_trashed_document() {
        let mut test = Fixture::new().await;
        let (id, revision) = test.publish(test.namespace).await;
        let worker = test.start();
        test.queue.enqueue(test.namespace, id.clone()).await;
        test.wait_idle(test.namespace).await;
        assert_eq!(test.indexed_revision(&id).await, Some(revision));

        test.storage
            .read()
            .await
            .trash_document(test.namespace, &id)
            .await
            .unwrap();
        test.queue.enqueue(test.namespace, id.clone()).await;
        test.wait_idle(test.namespace).await;
        assert_eq!(test.indexed_revision(&id).await, None);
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
        assert_eq!(test.indexed_revision(&id).await, None);

        test.queue.open_collection(test.namespace).await;
        test.queue.enqueue(test.namespace, id.clone()).await;
        test.wait_idle(test.namespace).await;
        assert_eq!(test.indexed_revision(&id).await, Some(revision));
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
        assert_eq!(test.indexed_revision(&id).await, None);
        test.progress.shutdown().await.unwrap();
        test.writer.shutdown().await.unwrap();
        test.storage.read().await.shutdown().await.unwrap();
    }
}
