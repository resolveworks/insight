//! App-owned dispatch queue for extraction jobs.
//!
//! Every extraction producer — the local import, a parent extraction that
//! emitted a linked blob, and the startup resume pass — enqueues through the
//! same queue. Jobs are coalesced by `(namespace, blob)` and the marker is held
//! until the worker finishes, so a blob has at most one queued or running job.
//! A job ensures an extraction exists, so a duplicate while it is active is
//! redundant rather than a needed follow-up; later enqueues find the committed
//! extraction and become cheap no-ops. Holding the marker also prevents several
//! workers from extracting the same blob in parallel.

use std::collections::HashSet;
use std::sync::Arc;

use iroh_docs::NamespaceId;
use tokio::sync::{mpsc, Mutex};

use super::progress::ProgressTracker;
use super::types::{ExtractJob, Stage};
use super::workers::SharedReceiver;

/// Cloneable dispatcher shared by every extraction producer and the workers.
#[derive(Clone)]
pub struct ExtractQueue {
    tx: mpsc::UnboundedSender<ExtractJob>,
    rx: SharedReceiver<ExtractJob>,
    queued: Arc<Mutex<HashSet<(NamespaceId, String)>>>,
    progress: ProgressTracker,
}

impl ExtractQueue {
    pub fn new(progress: ProgressTracker) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        Self {
            tx,
            rx: SharedReceiver::new_unbounded(rx),
            queued: Arc::new(Mutex::new(HashSet::new())),
            progress,
        }
    }

    /// Queue a blob for extraction unless one is already waiting. Progress
    /// enqueues exactly the jobs actually sent; a coalesced duplicate sends
    /// nothing and changes nothing.
    pub async fn enqueue(&self, namespace_id: NamespaceId, blob_id: String) {
        let key = (namespace_id, blob_id);
        let mut queued = self.queued.lock().await;
        if !queued.insert(key.clone()) {
            return;
        }
        self.progress
            .enqueue(&namespace_id.to_string(), Stage::Extract)
            .await;
        let _ = self.tx.send(ExtractJob {
            namespace_id: key.0,
            blob_id: key.1,
        });
    }

    /// Receive the next queued job.
    ///
    /// Its marker stays set until [`Self::finish`], so another producer cannot
    /// enqueue the same blob while this job runs.
    pub async fn recv(&self) -> Option<ExtractJob> {
        self.rx.recv().await
    }

    /// Release a job's marker after the worker has processed it.
    pub async fn finish(&self, job: &ExtractJob) {
        self.queued
            .lock()
            .await
            .remove(&(job.namespace_id, job.blob_id.clone()));
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    const QUIET: Duration = Duration::from_millis(200);

    fn tracker() -> (
        ProgressTracker,
        mpsc::UnboundedReceiver<crate::pipeline::AppEvent>,
    ) {
        let (events_tx, events_rx) = mpsc::unbounded_channel();
        (ProgressTracker::new(events_tx), events_rx)
    }

    async fn recv_within(queue: &ExtractQueue, budget: Duration) -> Option<ExtractJob> {
        tokio::time::timeout(budget, queue.recv())
            .await
            .ok()
            .flatten()
    }

    /// A second enqueue while the first job still waits is a no-op: it sends
    /// no job and adds no pending progress.
    #[tokio::test]
    async fn suppresses_duplicate_while_a_job_is_queued() {
        let (progress, _events) = tracker();
        let queue = ExtractQueue::new(progress.clone());
        let namespace = NamespaceId::default();

        queue.enqueue(namespace, "blob".to_string()).await;
        queue.enqueue(namespace, "blob".to_string()).await;

        let job = recv_within(&queue, Duration::from_secs(1))
            .await
            .expect("queued job was not sent");
        assert_eq!(job.blob_id, "blob");
        assert_eq!(job.namespace_id, namespace);
        assert!(
            recv_within(&queue, QUIET).await.is_none(),
            "duplicate enqueue sent a second job"
        );

        let progress = progress
            .get(&namespace.to_string())
            .await
            .expect("collection progress");
        assert_eq!(progress.extract.pending, 1);
        assert_eq!(progress.extract.total(), 1);
    }

    /// Receiving a job keeps its marker set, so the same blob cannot run twice
    /// in parallel. Releasing the marker after completion admits a later job.
    #[tokio::test]
    async fn holds_the_marker_until_the_worker_finishes() {
        let (progress, _events) = tracker();
        let queue = ExtractQueue::new(progress.clone());
        let namespace = NamespaceId::default();

        queue.enqueue(namespace, "blob".to_string()).await;
        let job = recv_within(&queue, Duration::from_secs(1))
            .await
            .expect("queued job was not sent");

        queue.enqueue(namespace, "blob".to_string()).await;
        queue.enqueue(namespace, "blob".to_string()).await;
        assert!(
            recv_within(&queue, QUIET).await.is_none(),
            "a duplicate was queued while the blob was active"
        );

        queue.finish(&job).await;
        queue.enqueue(namespace, "blob".to_string()).await;
        let next = recv_within(&queue, Duration::from_secs(1))
            .await
            .expect("enqueue after completion was suppressed");
        assert_eq!(next.blob_id, "blob");

        let progress = progress
            .get(&namespace.to_string())
            .await
            .expect("collection progress");
        assert_eq!(progress.extract.pending, 2);
        assert_eq!(progress.extract.total(), 2);
    }
}
