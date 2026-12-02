//! App-owned dispatch queue for extraction jobs.
//!
//! Every extraction producer — the local import, explicit retry, explicit
//! pending processing, and the startup resume pass — enqueues through the same
//! queue. Jobs are coalesced by `(namespace, document)`. A document has at most
//! one queued job and one running job, and an enqueue while it runs registers
//! at most one follow-up for after the run.

use std::collections::HashMap;
use std::sync::Arc;

use iroh_docs::NamespaceId;
use tokio::sync::{mpsc, Mutex};

use super::progress::ProgressTracker;
use super::types::{ExtractJob, Stage};
use super::workers::SharedReceiver;

/// Per-document dispatch state: waiting in the channel or running with an
/// optional coalesced follow-up.
enum DocumentState {
    Queued { retry_failed: bool },
    Running { follow_up: Option<bool> },
}

/// Cloneable dispatcher shared by every extraction producer and the workers.
#[derive(Clone)]
pub struct ExtractQueue {
    tx: mpsc::UnboundedSender<ExtractJob>,
    rx: SharedReceiver<ExtractJob>,
    states: Arc<Mutex<HashMap<(NamespaceId, String), DocumentState>>>,
    progress: ProgressTracker,
}

impl ExtractQueue {
    /// Build a queue that reports to `progress`.
    pub fn new(progress: ProgressTracker) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        Self {
            tx,
            rx: SharedReceiver::new_unbounded(rx),
            states: Arc::new(Mutex::new(HashMap::new())),
            progress,
        }
    }

    /// Queue a document for extraction.
    ///
    /// `retry_failed` asks the worker to replace a recorded `Failed` result.
    /// A duplicate while the document waits is redundant — except that an
    /// explicit retry upgrades a queued automatic job, so the retry is never
    /// silently dropped. A request while it runs is coalesced into at most one
    /// follow-up; progress for that follow-up is recorded when it is actually
    /// queued at finish, so the running job cannot report the collection idle
    /// first.
    pub async fn enqueue(
        &self,
        namespace_id: NamespaceId,
        document_id: String,
        retry_failed: bool,
    ) {
        let key = (namespace_id, document_id);
        let send = {
            let mut states = self.states.lock().await;
            match states.get_mut(&key) {
                None => {
                    states.insert(key.clone(), DocumentState::Queued { retry_failed });
                    true
                }
                Some(DocumentState::Queued {
                    retry_failed: queued,
                }) => {
                    *queued |= retry_failed;
                    false
                }
                Some(DocumentState::Running { follow_up }) => {
                    let previous = (*follow_up).unwrap_or(false);
                    *follow_up = Some(previous | retry_failed);
                    false
                }
            }
        };
        if !send {
            return;
        }

        self.progress
            .enqueue(&namespace_id.to_string(), Stage::Extract)
            .await;
        let _ = self.tx.send(ExtractJob {
            namespace_id: key.0,
            document_id: key.1,
            retry_failed,
        });
    }

    /// Receive the next queued job and mark its document running.
    ///
    /// While running, enqueues become a coalesced follow-up released by
    /// [`Self::finish`], so no second worker receives the document concurrently.
    pub async fn recv(&self) -> Option<ExtractJob> {
        let mut job = self.rx.recv().await?;
        let mut states = self.states.lock().await;
        let state = states
            .get_mut(&(job.namespace_id, job.document_id.clone()))
            .expect("extract job received with no queue state");
        match state {
            DocumentState::Queued { retry_failed } => {
                // A retry requested while this job waited upgrades it here,
                // so the worker sees it.
                job.retry_failed |= *retry_failed;
                *state = DocumentState::Running { follow_up: None };
            }
            DocumentState::Running { .. } => {
                panic!("extract job received for an already running document")
            }
        }
        Some(job)
    }

    /// Finish a running job and queue its coalesced follow-up, if any.
    ///
    /// The follow-up is queued before the completed job's progress is settled
    /// by the worker, so a pending follow-up is visible before the stage can
    /// report idle.
    pub async fn finish(&self, job: &ExtractJob) {
        let key = (job.namespace_id, job.document_id.clone());
        let follow_up = {
            let mut states = self.states.lock().await;
            let follow_up = match states.remove(&key) {
                Some(DocumentState::Running { follow_up }) => follow_up,
                Some(DocumentState::Queued { .. }) => {
                    panic!("extract job finished while still queued")
                }
                None => panic!("extract job finished with no queue state"),
            };
            if let Some(retry_failed) = follow_up {
                states.insert(key.clone(), DocumentState::Queued { retry_failed });
            }
            follow_up
        };
        let Some(retry_failed) = follow_up else {
            return;
        };

        self.progress
            .enqueue(&job.namespace_id.to_string(), Stage::Extract)
            .await;
        let _ = self.tx.send(ExtractJob {
            namespace_id: key.0,
            document_id: key.1,
            retry_failed,
        });
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio_util::sync::CancellationToken;

    use super::*;

    const QUIET: Duration = Duration::from_millis(200);

    fn tracker() -> (
        ProgressTracker,
        mpsc::UnboundedReceiver<crate::pipeline::AppEvent>,
    ) {
        let (events_tx, events_rx) = mpsc::unbounded_channel();
        (
            ProgressTracker::new(events_tx, CancellationToken::new()),
            events_rx,
        )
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

        queue.enqueue(namespace, "doc".to_string(), false).await;
        queue.enqueue(namespace, "doc".to_string(), false).await;

        let job = recv_within(&queue, Duration::from_secs(1))
            .await
            .expect("queued job was not sent");
        assert_eq!(job.document_id, "doc");
        assert_eq!(job.namespace_id, namespace);
        assert!(!job.retry_failed);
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

    /// An explicit retry while an automatic job waits upgrades that job
    /// instead of being dropped.
    #[tokio::test]
    async fn queued_job_is_upgraded_to_a_retry() {
        let (progress, _events) = tracker();
        let queue = ExtractQueue::new(progress.clone());
        let namespace = NamespaceId::default();

        queue.enqueue(namespace, "doc".to_string(), false).await;
        queue.enqueue(namespace, "doc".to_string(), true).await;

        let job = recv_within(&queue, Duration::from_secs(1))
            .await
            .expect("queued job was not sent");
        assert!(job.retry_failed, "the retry must reach the worker");
        assert!(recv_within(&queue, QUIET).await.is_none());
    }

    /// A duplicate while the document runs is coalesced into exactly one
    /// trailing job, released only after the running job finishes.
    #[tokio::test]
    async fn coalesces_requests_while_running_to_one_follow_up() {
        let (progress, _events) = tracker();
        let queue = ExtractQueue::new(progress.clone());
        let namespace = NamespaceId::default();

        queue.enqueue(namespace, "doc".to_string(), false).await;
        let job = recv_within(&queue, Duration::from_secs(1))
            .await
            .expect("queued job was not sent");

        queue.enqueue(namespace, "doc".to_string(), false).await;
        queue.enqueue(namespace, "doc".to_string(), false).await;
        assert!(
            recv_within(&queue, QUIET).await.is_none(),
            "a request while the document was running was dispatched immediately"
        );

        queue.finish(&job).await;
        let next = recv_within(&queue, Duration::from_secs(1))
            .await
            .expect("coalesced follow-up was not dispatched");
        assert_eq!(next.document_id, "doc");
        assert_eq!(next.namespace_id, namespace);
        assert!(
            recv_within(&queue, QUIET).await.is_none(),
            "more than one follow-up was dispatched"
        );

        let progress = progress
            .get(&namespace.to_string())
            .await
            .expect("collection progress");
        assert_eq!(progress.extract.pending, 2);
        assert_eq!(progress.extract.total(), 2);
    }

    /// A retry requested while the document runs is delivered as the follow-up.
    #[tokio::test]
    async fn retry_while_running_is_the_follow_up() {
        let (progress, _events) = tracker();
        let queue = ExtractQueue::new(progress);
        let namespace = NamespaceId::default();

        queue.enqueue(namespace, "doc".to_string(), false).await;
        let job = recv_within(&queue, Duration::from_secs(1))
            .await
            .expect("queued job was not sent");
        queue.enqueue(namespace, "doc".to_string(), true).await;
        queue.finish(&job).await;

        let follow_up = recv_within(&queue, Duration::from_secs(1))
            .await
            .expect("follow-up was not dispatched");
        assert!(follow_up.retry_failed);
    }
}
