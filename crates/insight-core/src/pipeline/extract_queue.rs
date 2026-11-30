//! App-owned dispatch queue for extraction jobs.
//!
//! Every extraction producer — the local import, a parent extraction that
//! emitted a linked source, the startup resume pass, and a restored root —
//! enqueues through the same queue. Jobs are coalesced by `(namespace, source)`.
//! A source has at most one queued job and one running job, and an enqueue while
//! it runs registers at most one follow-up for after the run. That follow-up is
//! what lets a restore arriving during an extraction that already judged the
//! source deleted still re-run afterwards. Two workers never extract the same
//! source concurrently.

use std::collections::HashMap;
use std::sync::Arc;

use iroh_docs::NamespaceId;
use tokio::sync::{mpsc, Mutex};

use super::progress::ProgressTracker;
use super::types::{ExtractJob, Stage};
use super::workers::SharedReceiver;

/// Per-source dispatch state: waiting in the channel or running with an
/// optional coalesced follow-up.
enum SourceState {
    Queued,
    Running { follow_up: bool },
}

/// Cloneable dispatcher shared by every extraction producer and the workers.
#[derive(Clone)]
pub struct ExtractQueue {
    tx: mpsc::UnboundedSender<ExtractJob>,
    rx: SharedReceiver<ExtractJob>,
    states: Arc<Mutex<HashMap<(NamespaceId, String), SourceState>>>,
    progress: ProgressTracker,
}

impl ExtractQueue {
    pub fn new(progress: ProgressTracker) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        Self {
            tx,
            rx: SharedReceiver::new_unbounded(rx),
            states: Arc::new(Mutex::new(HashMap::new())),
            progress,
        }
    }

    /// Queue a source for extraction.
    ///
    /// A duplicate while it waits is redundant. A request while it runs is
    /// coalesced into at most one follow-up; progress for that follow-up is
    /// recorded when it is actually queued at finish, so the running job cannot
    /// report the collection idle first.
    pub async fn enqueue(&self, namespace_id: NamespaceId, source_id: String) {
        let key = (namespace_id, source_id);
        let send = {
            let mut states = self.states.lock().await;
            match states.get_mut(&key) {
                None => {
                    states.insert(key.clone(), SourceState::Queued);
                    true
                }
                Some(SourceState::Queued) => false,
                Some(SourceState::Running { follow_up }) => {
                    *follow_up = true;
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
            source_id: key.1,
        });
    }

    /// Receive the next queued job and mark its source running.
    ///
    /// While running, enqueues become a coalesced follow-up released by
    /// [`Self::finish`], so no second worker receives the source concurrently.
    pub async fn recv(&self) -> Option<ExtractJob> {
        let job = self.rx.recv().await?;
        let mut states = self.states.lock().await;
        let state = states
            .get_mut(&(job.namespace_id, job.source_id.clone()))
            .expect("extract job received with no queue state");
        match state {
            SourceState::Queued => *state = SourceState::Running { follow_up: false },
            SourceState::Running { .. } => {
                panic!("extract job received for an already running source")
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
        let key = (job.namespace_id, job.source_id.clone());
        let follow_up = {
            let mut states = self.states.lock().await;
            match states.remove(&key) {
                Some(SourceState::Running { follow_up }) => follow_up,
                Some(SourceState::Queued) => {
                    panic!("extract job finished while still queued")
                }
                None => panic!("extract job finished with no queue state"),
            }
            .then(|| states.insert(key.clone(), SourceState::Queued))
            .is_some()
        };
        if !follow_up {
            return;
        }

        self.progress
            .enqueue(&job.namespace_id.to_string(), Stage::Extract)
            .await;
        let _ = self.tx.send(job.clone());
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

        queue.enqueue(namespace, "source".to_string()).await;
        queue.enqueue(namespace, "source".to_string()).await;

        let job = recv_within(&queue, Duration::from_secs(1))
            .await
            .expect("queued job was not sent");
        assert_eq!(job.source_id, "source");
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

    /// A duplicate while the source runs is coalesced into exactly one trailing
    /// job, released only after the running job finishes.
    #[tokio::test]
    async fn coalesces_requests_while_running_to_one_follow_up() {
        let (progress, _events) = tracker();
        let queue = ExtractQueue::new(progress.clone());
        let namespace = NamespaceId::default();

        queue.enqueue(namespace, "source".to_string()).await;
        let job = recv_within(&queue, Duration::from_secs(1))
            .await
            .expect("queued job was not sent");

        queue.enqueue(namespace, "source".to_string()).await;
        queue.enqueue(namespace, "source".to_string()).await;
        assert!(
            recv_within(&queue, QUIET).await.is_none(),
            "a request while the source was running was dispatched immediately"
        );

        queue.finish(&job).await;
        let next = recv_within(&queue, Duration::from_secs(1))
            .await
            .expect("coalesced follow-up was not dispatched");
        assert_eq!(next.source_id, "source");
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
}
