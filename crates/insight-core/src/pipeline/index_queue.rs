//! Shared dispatch for import, peer, startup and local index reconciliation.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

use iroh_docs::NamespaceId;
use tokio::sync::{oneshot, Mutex, Notify};
use tokio_util::sync::CancellationToken;

use super::progress::ProgressTracker;
use super::types::IndexJob;

/// The search outcome for one published import revision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ImportIndexOutcome {
    /// A committed search record covers this active, available revision.
    Searchable,
    /// This revision is no longer the active, available selection.
    Superseded,
    /// Search reconciliation failed; the publication remains in storage.
    Failed(String),
}

/// A publication waiting for its own revision's outcome.
#[derive(Debug)]
pub(super) struct ImportReply {
    pub(super) revision: String,
    pub(super) tx: oneshot::Sender<ImportIndexOutcome>,
}

type Key = (NamespaceId, String);

#[derive(Default)]
struct QueueState {
    // Each pending key has one FIFO slot, regardless of attached replies.
    ready: VecDeque<Key>,
    pending: HashMap<Key, Vec<ImportReply>>,
    closed: HashSet<NamespaceId>,
    // The single consumer resolves these barriers between batches, after it
    // has finished all running work and accounted for the purged jobs.
    closing: HashMap<NamespaceId, Vec<oneshot::Sender<()>>>,
    stopping: bool,
    stopped: bool,
}

impl QueueState {
    fn take_batch(&mut self, limit: usize) -> Option<Vec<IndexJob>> {
        if self.ready.is_empty() {
            return None;
        }
        let count = limit.min(self.ready.len());
        Some(
            self.ready
                .drain(..count)
                .map(|key| Self::take_job(&mut self.pending, key))
                .collect(),
        )
    }

    fn take_job(pending: &mut HashMap<Key, Vec<ImportReply>>, key: Key) -> IndexJob {
        let imports = pending.remove(&key).expect("queued job has no entry");
        let (namespace_id, document_id) = key;
        IndexJob {
            namespace_id,
            document_id,
            imports,
        }
    }
}

/// Cloneable dispatcher shared by every index producer and the index worker.
#[derive(Clone)]
pub struct IndexQueue {
    state: Arc<Mutex<QueueState>>,
    ready: Arc<Notify>,
    progress: ProgressTracker,
}

impl IndexQueue {
    /// Build a queue that reports to `progress`.
    pub fn new(progress: ProgressTracker) -> Self {
        Self {
            state: Arc::default(),
            ready: Arc::default(),
            progress,
        }
    }

    /// Queue a document for reconciliation unless one is already waiting.
    pub async fn enqueue(&self, namespace_id: NamespaceId, document_id: String) {
        self.push(namespace_id, document_id, None).await;
    }

    /// Attach a revision-specific reply to pending work, or queue a new job.
    /// An already running job may have observed older state, so it never
    /// takes new replies. The receiver closes without an outcome on shutdown.
    pub(super) async fn enqueue_import(
        &self,
        namespace_id: NamespaceId,
        document_id: String,
        revision: String,
    ) -> oneshot::Receiver<ImportIndexOutcome> {
        let (tx, rx) = oneshot::channel();
        self.push(
            namespace_id,
            document_id,
            Some(ImportReply { revision, tx }),
        )
        .await;
        rx
    }

    async fn push(
        &self,
        namespace_id: NamespaceId,
        document_id: String,
        reply: Option<ImportReply>,
    ) {
        let mut state = self.state.lock().await;
        if state.stopping {
            return;
        }
        if state.closed.contains(&namespace_id) {
            if let Some(reply) = reply {
                let _ = reply.tx.send(ImportIndexOutcome::Superseded);
            }
            return;
        }
        let key = (namespace_id, document_id);
        if let Some(imports) = state.pending.get_mut(&key) {
            imports.extend(reply);
            return;
        }
        self.progress
            .add_background(&namespace_id.to_string())
            .await;
        state.ready.push_back(key.clone());
        state.pending.insert(key, reply.into_iter().collect());
        self.ready.notify_one();
    }

    /// Close admission and wait until the worker has settled the collection's
    /// pending and running jobs. This barrier does not wait behind unrelated
    /// pending jobs. Call before deleting storage or index records.
    pub async fn close_collection(&self, namespace_id: NamespaceId) {
        let rx = {
            let mut state = self.state.lock().await;
            if state.stopped
                || (!state.closed.insert(namespace_id)
                    && !state.closing.contains_key(&namespace_id))
            {
                return;
            }
            let (tx, rx) = oneshot::channel();
            state.closing.entry(namespace_id).or_default().push(tx);
            self.ready.notify_one();
            rx
        };
        rx.await
            .expect("index worker dropped collection close barrier");
    }

    /// Allow a rejoined collection to enqueue again. Lifecycle callers must
    /// serialize this with close and the removal of the prior collection.
    pub async fn open_collection(&self, namespace_id: NamespaceId) {
        let mut state = self.state.lock().await;
        assert!(
            !state.closing.contains_key(&namespace_id),
            "cannot open a collection while its index queue is closing"
        );
        state.closed.remove(&namespace_id);
    }

    /// Take a batch of distinct keys together, before observing any of their
    /// storage state. The sole consumer settles the entire batch before taking
    /// another, so a follow-up cannot observe or write alongside its predecessor.
    pub(super) async fn recv_batch(
        &self,
        limit: usize,
        cancel: &CancellationToken,
    ) -> Option<Vec<IndexJob>> {
        loop {
            {
                let mut state = self.state.lock().await;
                if cancel.is_cancelled() {
                    return None;
                }
                self.purge_closed(&mut state).await;
                if cancel.is_cancelled() {
                    return None;
                }
                if let Some(jobs) = state.take_batch(limit) {
                    return Some(jobs);
                }
            }
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return None,
                _ = self.ready.notified() => {}
            }
        }
    }

    async fn purge_closed(&self, state: &mut QueueState) {
        if state.closing.is_empty() {
            return;
        }
        // Scan only the queued keys, not storage or the index. Retain the
        // order of unrelated work and do not run it before the close barrier.
        let mut purged = Vec::new();
        state.ready.retain(|key| {
            if state.closing.contains_key(&key.0) {
                purged.push(key.clone());
                false
            } else {
                true
            }
        });
        for key in purged {
            let job = QueueState::take_job(&mut state.pending, key);
            self.discard_pending(&job).await;
            for reply in job.imports {
                let _ = reply.tx.send(ImportIndexOutcome::Superseded);
            }
        }
        Self::release_closures(state);
    }

    async fn discard_pending(&self, job: &IndexJob) {
        let collection = job.namespace_id.to_string();
        self.progress.finish_background(&collection).await;
    }

    fn release_closures(state: &mut QueueState) {
        for tx in state.closing.drain().flat_map(|(_, waiters)| waiters) {
            let _ = tx.send(());
        }
    }

    /// Deliver settled work. Closing the collection takes precedence over a
    /// running job reporting its revision as searchable.
    pub(super) async fn reply(&self, job: IndexJob, outcome: impl Fn(&str) -> ImportIndexOutcome) {
        if job.imports.is_empty() {
            return;
        }
        let state = self.state.lock().await;
        if state.stopping {
            return;
        }
        for reply in job.imports {
            let result = if state.closed.contains(&job.namespace_id) {
                ImportIndexOutcome::Superseded
            } else {
                outcome(&reply.revision)
            };
            let _ = reply.tx.send(result);
        }
    }

    /// Reject new work while the worker waits for any submitted transaction.
    pub(super) async fn stop_admission(&self) {
        self.state.lock().await.stopping = true;
    }

    /// Drop all remaining replies and settle progress, after writer work
    /// started by the reconciliation worker has acknowledged completion.
    pub(super) async fn shutdown(&self) {
        let mut state = self.state.lock().await;
        state.stopping = true;
        while let Some(key) = state.ready.pop_front() {
            let job = QueueState::take_job(&mut state.pending, key);
            self.discard_pending(&job).await;
        }
        state.stopped = true;
        Self::release_closures(&mut state);
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::{sync::mpsc, time::timeout};

    use super::*;

    #[tokio::test(start_paused = true)]
    async fn import_replies_do_not_change_fifo_order() {
        let cancel = CancellationToken::new();
        let (events, _) = mpsc::unbounded_channel();
        let progress = ProgressTracker::new(events, cancel.child_token());
        let queue = IndexQueue::new(progress.clone());
        let namespace = NamespaceId::from([1; 32]);
        let collection = namespace.to_string();

        queue.enqueue(namespace, "first".into()).await;
        let mut second = queue
            .enqueue_import(namespace, "second".into(), "current".into())
            .await;
        queue.enqueue(namespace, "third".into()).await;
        let mut first = queue
            .enqueue_import(namespace, "first".into(), "old".into())
            .await;

        let jobs = timeout(Duration::from_secs(1), queue.recv_batch(3, &cancel))
            .await
            .expect("a batch is ready")
            .unwrap();
        let ids: Vec<_> = jobs.iter().map(|job| job.document_id.as_str()).collect();
        assert_eq!(ids, ["first", "second", "third"]);
        for job in jobs {
            progress.finish_background(&collection).await;
            queue
                .reply(job, |revision| match revision {
                    "current" => ImportIndexOutcome::Searchable,
                    _ => ImportIndexOutcome::Superseded,
                })
                .await;
        }
        assert_eq!(first.try_recv().unwrap(), ImportIndexOutcome::Superseded);
        assert_eq!(second.try_recv().unwrap(), ImportIndexOutcome::Searchable);
        queue.shutdown().await;
        cancel.cancel();
        progress.shutdown().await.unwrap();
    }
}
