//! Shared dispatch for import, peer, startup and local index reconciliation.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

use iroh_docs::NamespaceId;
use tokio::sync::{oneshot, Mutex, Notify};
use tokio_util::sync::CancellationToken;

use super::progress::ProgressTracker;
use super::types::IndexJob;

type Key = (NamespaceId, String);

#[derive(Default)]
struct QueueState {
    // Each pending key has one FIFO slot.
    ready: VecDeque<Key>,
    pending: HashSet<Key>,
    closed: HashSet<NamespaceId>,
    // The single consumer resolves these barriers between batches, after it
    // has finished all running work and accounted for the purged jobs.
    closing: HashMap<NamespaceId, Vec<oneshot::Sender<()>>>,
    check_gaps: bool,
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

    fn take_job(pending: &mut HashSet<Key>, key: Key) -> IndexJob {
        assert!(pending.remove(&key), "queued job has no entry");
        let (namespace_id, document_id) = key;
        IndexJob {
            namespace_id,
            document_id,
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
    /// Running work may have observed older state, so it gets a follow-up.
    pub async fn enqueue(&self, namespace_id: NamespaceId, document_id: String) {
        let mut state = self.state.lock().await;
        if !state.stopping {
            self.schedule(&mut state, namespace_id, document_id).await;
            self.ready.notify_one();
        }
    }

    async fn schedule(
        &self,
        state: &mut QueueState,
        namespace_id: NamespaceId,
        document_id: String,
    ) {
        if state.closed.contains(&namespace_id) {
            return;
        }
        let key = (namespace_id, document_id);
        if state.pending.contains(&key) {
            return;
        }
        self.progress
            .update_search(&namespace_id.to_string(), |s| s.pending += 1)
            .await;
        state.pending.insert(key.clone());
        state.ready.push_back(key);
    }

    /// One shared blob store backs every collection. Check only outstanding
    /// gaps when a burst of writes or acquisitions has settled.
    pub(super) async fn content_changed(&self) {
        // Observe gaps *after* the running batch records its outcomes. A blob
        // may have arrived between the availability check and the commit.
        self.state.lock().await.check_gaps = true;
        self.ready.notify_one();
    }

    pub(super) async fn observation_failed(&self, ns: NamespaceId) {
        self.progress
            .update_search(&ns.to_string(), |s| s.observing_failed = true)
            .await;
    }

    /// Close admission and wait until the worker has settled the collection's
    /// pending and running jobs. This barrier does not wait behind unrelated
    /// pending jobs. Call before removing the collection or deleting its index
    /// records.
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
                if state.ready.is_empty() && std::mem::take(&mut state.check_gaps) {
                    for (ns, id) in self.progress.unresolved().await {
                        self.schedule(&mut state, ns, id).await;
                    }
                }
                if let Some(jobs) = state.take_batch(limit) {
                    return Some(jobs);
                }
                if state.stopping {
                    return None;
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
        }
        Self::release_closures(state);
    }

    async fn discard_pending(&self, job: &IndexJob) {
        let collection = job.namespace_id.to_string();
        self.progress
            .update_search(&collection, |s| s.pending -= 1)
            .await;
    }

    fn release_closures(state: &mut QueueState) {
        for tx in state.closing.drain().flat_map(|(_, waiters)| waiters) {
            let _ = tx.send(());
        }
    }

    /// End the stream after the last accepted job. Wake an idle consumer too.
    pub(super) async fn close(&self) {
        self.state.lock().await.stopping = true;
        self.ready.notify_one();
    }

    /// Finish the worker. Only abrupt cancellation can leave jobs to discard.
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
