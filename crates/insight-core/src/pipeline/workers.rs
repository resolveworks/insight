//! Batched reconciliation of the disposable search index.

use std::collections::HashMap;
use std::sync::Arc;

use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;

use crate::search::{document_external_id, DocumentToIndex, IndexWorkerHandle};
use crate::storage::{DocumentHead, ResultState, Storage};

use super::index_queue::{ImportIndexOutcome, IndexQueue};
use super::progress::ProgressTracker;
use super::types::{IndexJob, Stage};

// Whole-document content is larger than typical milli records; keep the
// documents in one transaction bounded as well as the queue's active work.
const INDEX_BATCH: usize = 20;

/// Start the index worker. Artifact acquisition, never content-ready events,
/// schedules the follow-up when selected content is unavailable.
pub fn spawn_index_worker(
    queue: IndexQueue,
    storage: Arc<RwLock<Storage>>,
    index_worker: IndexWorkerHandle,
    progress: ProgressTracker,
    cancel: CancellationToken,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        while let Some(jobs) = queue.recv_batch(INDEX_BATCH, &cancel).await {
            let batch = reconcile_batch(&storage, &index_worker, &queue, &progress, &cancel, jobs);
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
    queue: &IndexQueue,
    progress: &ProgressTracker,
    cancel: &CancellationToken,
    jobs: Vec<IndexJob>,
) {
    let mut documents = Vec::new();
    let mut upserts = Vec::new();
    let mut evictions: HashMap<String, Vec<IndexJob>> = HashMap::new();
    for job in jobs {
        let collection = job.namespace_id.to_string();
        progress.start(&collection, Stage::Index).await;
        if cancel.is_cancelled() {
            finish(queue, progress, job, None, |_| {
                ImportIndexOutcome::Superseded
            })
            .await;
            continue;
        }
        match reconcile_document(storage, index_worker, &job).await {
            Ok(Prepared::Evict) => evictions.entry(collection).or_default().push(job),
            Ok(Prepared::Selected { revision, document }) => match document {
                Ok(Some(document)) => {
                    documents.push(document);
                    upserts.push((job, revision));
                }
                result => {
                    let error = result.err().map(|error| error.to_string());
                    finish_selected(storage, queue, progress, cancel, job, revision, error).await;
                }
            },
            Err(error) => {
                let error = error.to_string();
                finish(queue, progress, job, Some(&error), |_| {
                    ImportIndexOutcome::Failed(error.clone())
                })
                .await;
            }
        }
    }

    if !upserts.is_empty() {
        // This result covers a single transaction, not any of the evictions.
        let error = if cancel.is_cancelled() {
            None
        } else {
            index_worker
                .index_documents(documents)
                .await
                .err()
                .map(|error| error.to_string())
        };
        for (job, revision) in upserts {
            finish_selected(
                storage,
                queue,
                progress,
                cancel,
                job,
                revision,
                error.clone(),
            )
            .await;
        }
    }
    for (collection, jobs) in evictions {
        let error = if cancel.is_cancelled() {
            None
        } else {
            let ids = jobs.iter().map(|job| job.document_id.clone()).collect();
            index_worker
                .delete_documents(collection, ids)
                .await
                .err()
                .map(|error| error.to_string())
        };
        for job in jobs {
            // Whether or not deletion succeeded, this observation cannot
            // report an available revision to an import.
            finish(queue, progress, job, error.as_deref(), |_| {
                ImportIndexOutcome::Superseded
            })
            .await;
        }
    }
}

async fn finish_selected(
    storage: &RwLock<Storage>,
    queue: &IndexQueue,
    progress: &ProgressTracker,
    cancel: &CancellationToken,
    job: IndexJob,
    revision: String,
    mut error: Option<String>,
) {
    // Recheck only revisions we can acknowledge, after commit or the existing
    // identity read. Selection or membership can change while milli writes.
    let mut outcome = ImportIndexOutcome::Superseded;
    if !cancel.is_cancelled() && job.imports.iter().any(|reply| reply.revision == revision) {
        let current = storage
            .read()
            .await
            .is_active_revision_complete(job.namespace_id, &job.document_id, &revision)
            .await;
        match current {
            Ok(true) => {
                outcome = match &error {
                    Some(error) => ImportIndexOutcome::Failed(error.clone()),
                    None => ImportIndexOutcome::Searchable,
                };
            }
            Ok(false) => {}
            Err(check) => {
                outcome = ImportIndexOutcome::Failed(
                    error.get_or_insert_with(|| check.to_string()).clone(),
                );
            }
        }
    }
    finish(queue, progress, job, error.as_deref(), |requested| {
        if requested == revision {
            outcome.clone()
        } else {
            ImportIndexOutcome::Superseded
        }
    })
    .await;
}

async fn finish(
    queue: &IndexQueue,
    progress: &ProgressTracker,
    job: IndexJob,
    error: Option<&str>,
    outcome: impl Fn(&str) -> ImportIndexOutcome,
) {
    let collection = job.namespace_id.to_string();
    if let Some(error) = error {
        tracing::error!(document = %job.document_id, %error, "Index reconciliation failed");
        progress.finish_err(&collection, Stage::Index).await;
    } else {
        progress.finish_ok(&collection, Stage::Index).await;
    }
    queue.reply(job, outcome).await;
}

enum Prepared {
    Evict,
    Selected {
        revision: String,
        // None means milli already holds this revision and name.
        document: anyhow::Result<Option<DocumentToIndex>>,
    },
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
    match storage.artifact_complete(revision).await {
        Ok(true) => {}
        Ok(false) => return Ok(Prepared::Evict),
        Err(error) => {
            return Ok(Prepared::Selected {
                revision: revision.to_string(),
                document: Err(error),
            })
        }
    }
    let document = async {
        if index_worker
            .indexed_identity(&collection, &head.id)
            .await?
            .is_some_and(|(indexed_revision, name)| {
                indexed_revision == revision && name == record.name
            })
        {
            return Ok(None);
        }
        let evidence = storage.evidence(namespace, &head).await?.ok_or_else(|| {
            anyhow::anyhow!("complete selected artifact {revision} has no evidence")
        })?;
        Ok(Some(DocumentToIndex {
            id: document_external_id(&collection, &head.id),
            document_id: head.id.clone(),
            document_name: record.name.clone(),
            content: evidence.text,
            result_revision: revision.to_string(),
            collection_id: collection,
        }))
    }
    .await;
    Ok(Prepared::Selected {
        revision: revision.to_string(),
        document,
    })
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

    use crate::{search, Diagnostics, Extraction};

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
            let (events, _) = mpsc::unbounded_channel();
            let progress = ProgressTracker::new(events, cancel.child_token());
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
            (published.document.id, published.published_revision.unwrap())
        }

        async fn is_active(&self, namespace: NamespaceId) -> bool {
            self.progress
                .get(&namespace.to_string())
                .await
                .unwrap()
                .is_active()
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
            mime: "text/plain".to_string(),
            text: text.to_string(),
            figures: Vec::new(),
            diagnostics: Diagnostics::default(),
        }
    }

    async fn outcome(rx: oneshot::Receiver<ImportIndexOutcome>) -> ImportIndexOutcome {
        timeout(DEADLINE, rx).await.unwrap().unwrap()
    }

    #[tokio::test]
    async fn reconciles_coalesced_replies_for_their_exact_revision() {
        let test = Fixture::new().await;
        let (id, revision) = test.publish(test.namespace).await;
        test.queue.enqueue(test.namespace, id.clone()).await;
        let first = test
            .queue
            .enqueue_import(test.namespace, id.clone(), revision.clone())
            .await;
        let second = test
            .queue
            .enqueue_import(test.namespace, id.clone(), revision.clone())
            .await;
        let stale = test
            .queue
            .enqueue_import(test.namespace, id.clone(), "old revision".to_string())
            .await;
        assert!(test.is_active(test.namespace).await);
        let worker = test.start();

        assert_eq!(outcome(first).await, ImportIndexOutcome::Searchable);
        assert_eq!(outcome(second).await, ImportIndexOutcome::Searchable);
        assert_eq!(outcome(stale).await, ImportIndexOutcome::Superseded);
        assert_eq!(
            test.indexed_revision(&id).await.as_deref(),
            Some(revision.as_str())
        );
        assert!(!test.is_active(test.namespace).await);

        let confirmed = test
            .queue
            .enqueue_import(test.namespace, id.clone(), revision.clone())
            .await;
        assert_eq!(outcome(confirmed).await, ImportIndexOutcome::Searchable);
        test.storage
            .read()
            .await
            .trash_document(test.namespace, &id)
            .await
            .unwrap();
        let evicted = test
            .queue
            .enqueue_import(test.namespace, id.clone(), revision)
            .await;
        assert_eq!(outcome(evicted).await, ImportIndexOutcome::Superseded);
        assert_eq!(test.indexed_revision(&id).await, None);
        test.stop(worker).await;
    }

    #[tokio::test]
    async fn selection_changed_before_commit_supersedes_old_reply_and_indexes_follow_up() {
        let test = Fixture::new().await;
        let (id, first) = test.publish(test.namespace).await;
        let second = test
            .storage
            .read()
            .await
            .publish_extraction(test.namespace, &id, extraction("replacement evidence"))
            .await
            .unwrap();

        // An already searchable document in a different collection can be
        // acknowledged without waiting for any index writes in its batch.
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

        let first_reply = test
            .queue
            .enqueue_import(test.namespace, id.clone(), first)
            .await;
        let already_searchable = test
            .queue
            .enqueue_import(other, other_id, other_revision)
            .await;
        let worker = test.start();
        assert_eq!(
            outcome(already_searchable).await,
            ImportIndexOutcome::Searchable
        );
        assert!(!test.is_active(other).await);
        assert!(test.is_active(test.namespace).await);

        test.storage
            .read()
            .await
            .select_extraction(test.namespace, &id, &second)
            .await
            .unwrap();
        let second_reply = test
            .queue
            .enqueue_import(test.namespace, id.clone(), second.clone())
            .await;
        release_tx.send(()).unwrap();
        blocker.await.unwrap();

        assert_eq!(outcome(first_reply).await, ImportIndexOutcome::Superseded);
        assert_eq!(outcome(second_reply).await, ImportIndexOutcome::Searchable);
        assert_eq!(test.indexed_revision(&id).await, Some(second));
        test.stop(worker).await;
    }

    #[tokio::test]
    async fn writer_failure_does_not_remove_the_publication() {
        let test = Fixture::new().await;
        let (id, revision) = test.publish(test.namespace).await;
        test.writer.shutdown().await.unwrap();
        let failed = test
            .queue
            .enqueue_import(test.namespace, id.clone(), revision.clone())
            .await;
        let stale = test
            .queue
            .enqueue_import(test.namespace, id.clone(), "old revision".to_string())
            .await;
        let worker = test.start();

        assert!(matches!(
            outcome(failed).await,
            ImportIndexOutcome::Failed(_)
        ));
        assert_eq!(outcome(stale).await, ImportIndexOutcome::Superseded);
        let storage = test.storage.read().await;
        let head = storage
            .document_head(test.namespace, &id)
            .await
            .unwrap()
            .unwrap();
        assert!(head.is_active());
        assert_eq!(head.revision(), Some(revision.as_str()));
        assert!(storage.artifact_complete(&revision).await.unwrap());
        drop(storage);
        test.stop(worker).await;
    }

    #[tokio::test]
    async fn collection_close_settles_pending_even_with_unrelated_work_ahead() {
        let test = Fixture::new().await;
        let (id, revision) = test.publish(test.namespace).await;
        let unrelated = NamespaceId::from([1u8; 32]);
        test.queue.enqueue(unrelated, id.clone()).await;
        let pending = test
            .queue
            .enqueue_import(test.namespace, id.clone(), revision.clone())
            .await;
        let queue = test.queue.clone();
        let close = queue.close_collection(test.namespace);
        tokio::pin!(close);
        assert!(futures::poll!(&mut close).is_pending());

        // The unrelated job cannot read storage. Closing must still be able
        // to discard the target job without waiting for the unrelated one.
        let storage = test.storage.write().await;
        let worker = test.start();
        timeout(DEADLINE, close).await.unwrap();
        assert_eq!(outcome(pending).await, ImportIndexOutcome::Superseded);
        assert!(!test.is_active(test.namespace).await);
        let rejected = test
            .queue
            .enqueue_import(test.namespace, id.clone(), revision.clone())
            .await;
        assert_eq!(outcome(rejected).await, ImportIndexOutcome::Superseded);
        drop(storage);
        assert_eq!(test.indexed_revision(&id).await, None);

        test.queue.open_collection(test.namespace).await;
        let rejoined = test
            .queue
            .enqueue_import(test.namespace, id.clone(), revision)
            .await;
        assert_eq!(outcome(rejoined).await, ImportIndexOutcome::Searchable);
        test.stop(worker).await;
    }

    #[tokio::test]
    async fn shutdown_drops_pending_replies_and_balances_progress() {
        let test = Fixture::new().await;
        let (id, revision) = test.publish(test.namespace).await;
        let pending = test
            .queue
            .enqueue_import(test.namespace, id.clone(), revision.clone())
            .await;
        assert!(test.is_active(test.namespace).await);
        test.cancel.cancel();
        let worker = test.start();
        assert!(timeout(DEADLINE, pending).await.unwrap().is_err());
        let rejected = test
            .queue
            .enqueue_import(test.namespace, id.clone(), revision)
            .await;
        assert!(timeout(DEADLINE, rejected).await.unwrap().is_err());
        assert!(!test.is_active(test.namespace).await);
        assert_eq!(test.indexed_revision(&id).await, None);
        test.stop(worker).await;
    }
}
