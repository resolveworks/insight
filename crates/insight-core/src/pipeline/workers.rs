//! Batched reconciliation of the disposable search index.

use std::collections::HashMap;
use std::sync::Arc;

use tokio::sync::{mpsc, Mutex, RwLock};
use tokio_util::sync::CancellationToken;

use crate::search::{document_external_id, DocumentToIndex, IndexWorkerHandle};
use crate::storage::{ResultState, Storage};

use super::index_queue::IndexQueue;
use super::progress::ProgressTracker;
use super::types::{IndexJob, Stage};

/// Shared receiver for the index queue.
pub struct SharedReceiver<T> {
    rx: Arc<Mutex<mpsc::UnboundedReceiver<T>>>,
}

impl<T> SharedReceiver<T> {
    /// Share a channel receiver.
    pub fn new_unbounded(rx: mpsc::UnboundedReceiver<T>) -> Self {
        Self {
            rx: Arc::new(Mutex::new(rx)),
        }
    }

    /// Receive the next item.
    pub async fn recv(&self) -> Option<T> {
        self.rx.lock().await.recv().await
    }

    /// Receive without waiting.
    pub async fn try_recv(&self) -> Option<T> {
        self.rx.try_lock().ok()?.try_recv().ok()
    }
}

impl<T> Clone for SharedReceiver<T> {
    fn clone(&self) -> Self {
        Self {
            rx: self.rx.clone(),
        }
    }
}

const INDEX_BATCH: usize = 32;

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
        loop {
            let first = tokio::select! {
                biased;
                _ = cancel.cancelled() => break,
                job = queue.recv() => job,
            };
            let Some(first) = first else {
                break;
            };
            let mut jobs = vec![first];
            while jobs.len() < INDEX_BATCH {
                let Some(job) = queue.try_recv().await else {
                    break;
                };
                jobs.push(job);
            }
            tokio::select! {
                biased;
                _ = cancel.cancelled() => break,
                () = reconcile_batch(&storage, &index_worker, &progress, jobs) => {}
            }
        }
    })
}

async fn reconcile_batch(
    storage: &RwLock<Storage>,
    index_worker: &IndexWorkerHandle,
    progress: &ProgressTracker,
    jobs: Vec<IndexJob>,
) {
    let mut documents = Vec::new();
    let mut positions = Vec::new();
    let mut evictions: HashMap<String, (Vec<String>, Vec<usize>)> = HashMap::new();
    let mut errors: Vec<Option<String>> = vec![None; jobs.len()];
    for (position, job) in jobs.iter().enumerate() {
        progress
            .start(&job.namespace_id.to_string(), Stage::Index)
            .await;
        match reconcile_document(storage, index_worker, job).await {
            Ok(Reconciled::Index(document)) => {
                positions.push(position);
                documents.push(document);
            }
            Ok(Reconciled::Evict) => {
                let group = evictions.entry(job.namespace_id.to_string()).or_default();
                group.0.push(job.document_id.clone());
                group.1.push(position);
            }
            Ok(Reconciled::Idle) => {}
            Err(error) => errors[position] = Some(error.to_string()),
        }
    }
    if !documents.is_empty() {
        if let Err(error) = index_worker.index_documents(documents).await {
            for position in positions {
                errors[position] = Some(error.to_string());
            }
        }
    }
    for (collection, (ids, positions)) in evictions {
        if let Err(error) = index_worker.delete_documents(collection, ids).await {
            for position in positions {
                errors[position] = Some(error.to_string());
            }
        }
    }
    for (job, error) in jobs.iter().zip(errors) {
        let collection = job.namespace_id.to_string();
        if let Some(error) = error {
            tracing::error!(document = %job.document_id, %error, "Index reconciliation failed");
            progress.finish_err(&collection, Stage::Index).await;
        } else {
            progress.finish_ok(&collection, Stage::Index).await;
        }
    }
}

enum Reconciled {
    Idle,
    Index(DocumentToIndex),
    Evict,
}

async fn reconcile_document(
    storage: &RwLock<Storage>,
    index_worker: &IndexWorkerHandle,
    job: &IndexJob,
) -> anyhow::Result<Reconciled> {
    let namespace = job.namespace_id;
    let collection = namespace.to_string();
    let storage = storage.read().await;
    let Some(head) = storage.document_head(namespace, &job.document_id).await? else {
        return Ok(Reconciled::Evict);
    };
    if !head.is_active() {
        return Ok(Reconciled::Evict);
    }
    let (Some(record), ResultState::Ready { revision, .. }) = (&head.record, &head.result) else {
        return Ok(Reconciled::Evict);
    };
    if !storage.artifact_complete(revision).await? {
        return Ok(Reconciled::Evict);
    }
    if index_worker
        .indexed_identity(&collection, &head.id)
        .await?
        .as_ref()
        == Some(&(revision.clone(), record.name.clone()))
    {
        return Ok(Reconciled::Idle);
    }
    let evidence = storage
        .evidence(namespace, &head)
        .await?
        .ok_or_else(|| anyhow::anyhow!("complete selected artifact {revision} has no evidence"))?;
    Ok(Reconciled::Index(DocumentToIndex {
        id: document_external_id(&collection, &head.id),
        document_id: head.id.clone(),
        document_name: record.name.clone(),
        content: evidence.text,
        result_revision: revision.clone(),
        collection_id: collection,
    }))
}
