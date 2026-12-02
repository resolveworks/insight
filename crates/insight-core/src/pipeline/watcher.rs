//! Collection watcher for peer changes.
//!
//! Local mutations hand their work off explicitly. The watcher reacts to
//! entries that arrive from peers: it records which documents changed, which
//! documents are waiting for content that has not landed, and — in batches —
//! asks the pipeline to reconcile exactly those documents.
//!
//! It never scans the collection: a changed `doc/` or `result/` entry names its
//! document, and content that lands releases the documents that were waiting on
//! that hash. A whole sync burst therefore costs one invalidation and one job
//! per touched document.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use futures::{Stream, StreamExt};
use iroh_blobs::Hash;
use iroh_docs::{ContentStatus, NamespaceId};
use tokio::sync::{mpsc, RwLock};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::storage::{
    blob_hash_from_key, document_id_from_key, LastSyncSummary, LiveEvent, SharingTracker, Storage,
    COLLECTION_KEY,
};

use super::extract_queue::ExtractQueue;
use super::index_queue::IndexQueue;
use super::recovery::RecoveryQueue;
use super::workers::WaitingContent;
use super::AppEvent;

/// How long a burst of peer changes is collected before it is reconciled.
const BATCH_WINDOW: Duration = Duration::from_millis(200);

/// Dispatch channels for watcher-originated work.
pub struct JobSenders {
    /// Extraction queue.
    pub extract: ExtractQueue,
    /// Index reconciliation queue.
    pub index: IndexQueue,
    /// Application events.
    pub events: mpsc::UnboundedSender<AppEvent>,
    /// Live sharing state.
    pub sharing: SharingTracker,
    /// Documents waiting for content.
    pub waiting: WaitingContent,
    /// Asks content recovery to reconcile a collection's entries.
    pub recovery: RecoveryQueue,
}

/// Watches a collection for peer events and dispatches document work.
pub struct CollectionWatcher {
    cancel: CancellationToken,
    task: JoinHandle<()>,
}

impl CollectionWatcher {
    /// Spawn a watcher for a collection.
    ///
    /// Subscribes to iroh-docs events before returning, so a caller that starts
    /// sync afterwards cannot miss the first neighbor or sync events.
    pub async fn spawn(
        namespace_id: NamespaceId,
        storage: Arc<RwLock<Storage>>,
        senders: JobSenders,
        cancel: CancellationToken,
    ) -> anyhow::Result<Self> {
        let (doc, stream) = {
            let storage_guard = storage.read().await;
            storage_guard.subscribe(namespace_id).await?
        };
        let cancel_clone = cancel.clone();

        let task = tokio::spawn(async move {
            let result = run_watcher(
                namespace_id,
                stream,
                storage.clone(),
                senders,
                cancel_clone.clone(),
            )
            .await;
            if let Err(ref e) = result {
                if !cancel_clone.is_cancelled() {
                    tracing::error!(
                        namespace = %namespace_id,
                        error = %e,
                        "CollectionWatcher error"
                    );
                }
            }
            // The watcher holds the replica open for as long as it consumes
            // its events.
            if let Err(e) = doc.close().await {
                tracing::warn!(
                    namespace = %namespace_id,
                    error = %e,
                    "Failed to close watched collection replica"
                );
            }
        });

        Ok(Self { cancel, task })
    }

    /// Stop the watcher and wait for its task to finish.
    pub async fn shutdown(self) -> anyhow::Result<()> {
        self.cancel.cancel();
        self.task.await.context("CollectionWatcher task failed")?;
        Ok(())
    }
}

/// The watcher's collected state for one collection.
#[derive(Default)]
struct Batch {
    /// Documents whose entries changed since the last flush.
    touched: HashSet<String>,
}

async fn run_watcher(
    namespace_id: NamespaceId,
    stream: impl Stream<Item = anyhow::Result<LiveEvent>> + Send + Unpin + 'static,
    storage: Arc<RwLock<Storage>>,
    senders: JobSenders,
    cancel: CancellationToken,
) -> anyhow::Result<()> {
    tokio::pin!(stream);

    let mut batch = Batch::default();
    let mut pending_content: HashMap<Hash, HashSet<String>> = HashMap::new();
    tracing::info!(namespace = %namespace_id, "CollectionWatcher started");

    loop {
        let flush_deadline = if batch.touched.is_empty() {
            None
        } else {
            Some(tokio::time::Instant::now() + BATCH_WINDOW)
        };

        tokio::select! {
            biased;

            _ = cancel.cancelled() => {
                tracing::debug!(namespace = %namespace_id, "CollectionWatcher cancelled");
                break;
            }

            _ = async {
                match flush_deadline {
                    Some(deadline) => tokio::time::sleep_until(deadline).await,
                    None => std::future::pending().await,
                }
            } => {
                flush(namespace_id, &storage, &senders, &mut batch).await;
            }

            event = stream.next() => {
                match event {
                    Some(Ok(live_event)) => {
                        handle_event(
                            &live_event,
                            namespace_id,
                            &senders,
                            &mut batch,
                            &mut pending_content,
                        )
                        .await;
                    }
                    Some(Err(e)) => {
                        tracing::warn!(
                            namespace = %namespace_id,
                            error = %e,
                            "Event stream error"
                        );
                    }
                    None => {
                        tracing::debug!(namespace = %namespace_id, "Event stream ended");
                        break;
                    }
                }
            }
        }
    }

    flush(namespace_id, &storage, &senders, &mut batch).await;
    tracing::info!(namespace = %namespace_id, "CollectionWatcher stopped");
    Ok(())
}

async fn handle_event(
    event: &LiveEvent,
    namespace_id: NamespaceId,
    senders: &JobSenders,
    batch: &mut Batch,
    pending_content: &mut HashMap<Hash, HashSet<String>>,
) {
    match event {
        LiveEvent::NeighborUp(peer) => {
            senders.sharing.peer_connected(namespace_id, *peer).await;
            sharing_changed(namespace_id, senders);
            // A peer that just joined can serve content this one is missing;
            // the content itself is named by the collection's entries.
            trigger_recovery(namespace_id, senders);
            return;
        }
        LiveEvent::NeighborDown(peer) => {
            senders.sharing.peer_disconnected(namespace_id, *peer).await;
            sharing_changed(namespace_id, senders);
            return;
        }
        LiveEvent::SyncFinished(event) => {
            let summary = match &event.result {
                Ok(details) => LastSyncSummary {
                    peer: event.peer.fmt_short().to_string(),
                    finished_at: chrono::DateTime::<chrono::Utc>::from(event.finished),
                    entries_received: details.entries_received,
                    entries_sent: details.entries_sent,
                    error: None,
                },
                Err(message) => LastSyncSummary {
                    peer: event.peer.fmt_short().to_string(),
                    finished_at: chrono::DateTime::<chrono::Utc>::from(event.finished),
                    entries_received: 0,
                    entries_sent: 0,
                    error: Some(message.clone()),
                },
            };
            senders.sharing.sync_finished(namespace_id, summary).await;
            sharing_changed(namespace_id, senders);
            invalidate(namespace_id, senders);
            // A sync can deliver keys whose content the peer has not sent yet,
            // and can end with content still missing from an earlier session.
            trigger_recovery(namespace_id, senders);
            return;
        }
        LiveEvent::ContentReady { hash } => {
            let waiting = release(namespace_id, *hash, senders, pending_content).await;
            batch.touched.extend(waiting);
            return;
        }
        _ => {}
    }

    let (key_bytes, content_status, content_hash) = match event {
        // A local import hands its work off explicitly; local entries never
        // drive the watcher.
        LiveEvent::InsertLocal { .. } => return,
        LiveEvent::InsertRemote {
            entry,
            content_status,
            ..
        } => (entry.key(), *content_status, entry.content_hash()),
        _ => return,
    };

    let Ok(key) = std::str::from_utf8(key_bytes) else {
        tracing::warn!(key = ?key_bytes, "Ignoring a peer entry whose key is not UTF-8");
        return;
    };

    // The collection's display metadata is not a document: a peer that renames
    // the collection invalidates its readers, and there is nothing to
    // reconcile.
    if key.as_bytes() == COLLECTION_KEY {
        if content_status == ContentStatus::Complete {
            invalidate(namespace_id, senders);
        }
        return;
    }

    // A blob entry names the content it publishes: release whatever was
    // waiting for it. Nothing else has to be reconciled for a blob on its own.
    if let Some(hash) = blob_hash_from_key(key) {
        if content_status == ContentStatus::Complete {
            if let Ok(hash) = hash.parse::<Hash>() {
                let waiting = release(namespace_id, hash, senders, pending_content).await;
                batch.touched.extend(waiting);
            }
        }
        return;
    }

    let Some(document_id) = document_id_from_key(key) else {
        return;
    };
    let document_id = document_id.to_string();
    batch.touched.insert(document_id.clone());

    if content_status != ContentStatus::Complete {
        // The entry arrived before its content blob. The record's own hash is
        // what has to land before the document can be read, so the document is
        // grouped by the hash it needs rather than polled.
        tracing::debug!(
            document_id = %document_id,
            "Remote entry pending content; waiting for its content"
        );
        senders
            .waiting
            .wait(&content_hash.to_hex(), namespace_id, document_id.clone())
            .await;
        pending_content
            .entry(content_hash)
            .or_default()
            .insert(document_id);
    }
}

/// Release every document waiting on `hash`.
async fn release(
    namespace_id: NamespaceId,
    hash: Hash,
    senders: &JobSenders,
    pending_content: &mut HashMap<Hash, HashSet<String>>,
) -> HashSet<String> {
    let mut released: HashSet<String> = pending_content
        .remove(&hash)
        .unwrap_or_default()
        .into_iter()
        .collect();
    for document in senders.waiting.release_in(namespace_id, hash).await {
        released.insert(document);
    }
    released
}

/// Reconcile the documents a batch touched, then tell the application that the
/// collection changed.
async fn flush(
    namespace_id: NamespaceId,
    storage: &RwLock<Storage>,
    senders: &JobSenders,
    batch: &mut Batch,
) {
    if batch.touched.is_empty() {
        return;
    }
    let touched: Vec<String> = batch.touched.drain().collect();
    tracing::debug!(
        namespace = %namespace_id,
        documents = touched.len(),
        "Reconciling changed documents"
    );
    super::schedule_documents(
        storage,
        &senders.extract,
        &senders.index,
        namespace_id,
        &touched,
    )
    .await;
    invalidate(namespace_id, senders);
}

/// Ask content recovery to reconcile this collection's entries.
///
/// The request is only a hint: recovery asks the connected peers for exactly
/// the blobs the collection's entries name and this peer does not hold, and a
/// burst of hints coalesces into one pending scan for the collection.
fn trigger_recovery(namespace_id: NamespaceId, senders: &JobSenders) {
    senders.recovery.request_scan(namespace_id);
}

/// Tell the application layer that a peer changed this collection's entries.
fn invalidate(namespace_id: NamespaceId, senders: &JobSenders) {
    let _ = senders.events.send(AppEvent::CollectionInvalidated {
        namespace: namespace_id,
    });
}

/// Tell the application layer that a collection's live sharing state changed.
fn sharing_changed(namespace_id: NamespaceId, senders: &JobSenders) {
    let _ = senders.events.send(AppEvent::SharingStatusChanged {
        namespace: Some(namespace_id),
    });
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use iroh::SecretKey;
    use iroh_docs::{AuthorId, Entry, Record, RecordIdentifier};
    use tokio::sync::mpsc;

    use super::*;
    use crate::pipeline::{IndexJob, ProgressTracker};

    async fn recv_within<T>(rx: &mut mpsc::UnboundedReceiver<T>, budget: Duration) -> Option<T> {
        tokio::time::timeout(budget, rx.recv()).await.ok().flatten()
    }

    async fn recv_job(queue: &IndexQueue, budget: Duration) -> Option<IndexJob> {
        tokio::time::timeout(budget, queue.recv())
            .await
            .ok()
            .flatten()
    }

    async fn await_invalidation(
        rx: &mut mpsc::UnboundedReceiver<AppEvent>,
        namespace: NamespaceId,
        budget: Duration,
    ) -> bool {
        let deadline = Instant::now() + budget;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            match recv_within(rx, remaining).await {
                Some(AppEvent::CollectionInvalidated { namespace: ns }) if ns == namespace => {
                    return true;
                }
                Some(_) => continue,
                None => return false,
            }
        }
    }

    fn dispatch() -> (
        JobSenders,
        IndexQueue,
        mpsc::UnboundedReceiver<AppEvent>,
        WaitingContent,
    ) {
        let (events_tx, events_rx) = mpsc::unbounded_channel();
        let progress = ProgressTracker::new(events_tx.clone(), CancellationToken::new());
        let queue = IndexQueue::new(progress.clone());
        let waiting = WaitingContent::default();
        let senders = JobSenders {
            extract: ExtractQueue::new(progress),
            index: queue.clone(),
            events: events_tx,
            sharing: SharingTracker::new(),
            waiting: waiting.clone(),
            recovery: RecoveryQueue::default(),
        };
        (senders, queue, events_rx, waiting)
    }

    fn entry(namespace: NamespaceId, key: &str) -> Entry {
        Entry::new(
            RecordIdentifier::new(namespace, AuthorId::default(), key.as_bytes()),
            Record::new(Hash::new(key.as_bytes()), key.len() as u64, 0),
        )
    }

    fn insert_remote(
        namespace: NamespaceId,
        key: &str,
        content_status: ContentStatus,
    ) -> LiveEvent {
        LiveEvent::InsertRemote {
            from: SecretKey::generate().public(),
            entry: entry(namespace, key),
            content_status,
        }
    }

    /// Local entries are handed off explicitly by the import and extract
    /// stages; the watcher must not queue work or invalidate for them.
    #[tokio::test]
    async fn ignores_local_entries() {
        let namespace = NamespaceId::default();
        let (senders, queue, mut events_rx, _waiting) = dispatch();
        let mut batch = Batch::default();
        let mut pending = HashMap::new();

        for key in [
            "doc/abc",
            "result/abc",
            "blob/abc",
            "collection",
            "unrelated",
        ] {
            handle_event(
                &LiveEvent::InsertLocal {
                    entry: entry(namespace, key),
                },
                namespace,
                &senders,
                &mut batch,
                &mut pending,
            )
            .await;
        }

        assert!(batch.touched.is_empty());
        assert!(recv_job(&queue, Duration::from_millis(100)).await.is_none());
        assert!(
            !await_invalidation(&mut events_rx, namespace, Duration::from_millis(100)).await,
            "local entries must not invalidate the collection"
        );
    }

    /// A complete remote record marks its document for reconciliation without
    /// waiting for content.
    #[tokio::test]
    async fn complete_remote_records_touch_their_document() {
        let namespace = NamespaceId::default();
        let (senders, _queue, _events, waiting) = dispatch();
        let mut batch = Batch::default();
        let mut pending = HashMap::new();

        for key in ["doc/abc", "result/abc"] {
            handle_event(
                &insert_remote(namespace, key, ContentStatus::Complete),
                namespace,
                &senders,
                &mut batch,
                &mut pending,
            )
            .await;
        }

        assert_eq!(batch.touched, HashSet::from(["abc".to_string()]));
        assert_eq!(waiting.len().await, 0);
    }

    /// A remote record whose content has not landed waits on that hash; the
    /// matching content arrives later and releases exactly that document.
    #[tokio::test]
    async fn missing_record_content_waits_for_the_hash() {
        let namespace = NamespaceId::default();
        let (senders, _queue, _events, waiting) = dispatch();
        let mut batch = Batch::default();
        let mut pending = HashMap::new();

        let event = insert_remote(namespace, "result/abc", ContentStatus::Missing);
        let LiveEvent::InsertRemote { entry, .. } = &event else {
            unreachable!()
        };
        let content_hash = entry.content_hash();

        handle_event(&event, namespace, &senders, &mut batch, &mut pending).await;
        assert_eq!(batch.touched, HashSet::from(["abc".to_string()]));
        assert_eq!(waiting.len().await, 1);

        handle_event(
            &LiveEvent::ContentReady { hash: content_hash },
            namespace,
            &senders,
            &mut batch,
            &mut pending,
        )
        .await;
        assert_eq!(
            waiting.len().await,
            0,
            "content ready releases the waiting document"
        );
        assert!(batch.touched.contains("abc"));
    }

    /// A peer that renames the collection invalidates its readers, and adds no
    /// document work.
    #[tokio::test]
    async fn a_renamed_collection_invalidates_its_readers() {
        let namespace = NamespaceId::default();
        let (senders, queue, mut events_rx, waiting) = dispatch();
        let mut batch = Batch::default();
        let mut pending = HashMap::new();

        handle_event(
            &insert_remote(namespace, "collection", ContentStatus::Complete),
            namespace,
            &senders,
            &mut batch,
            &mut pending,
        )
        .await;

        assert!(
            await_invalidation(&mut events_rx, namespace, Duration::from_secs(1)).await,
            "renaming a collection invalidates its readers"
        );
        assert!(batch.touched.is_empty(), "metadata is not a document");
        assert!(recv_job(&queue, Duration::from_millis(100)).await.is_none());
        assert_eq!(waiting.len().await, 0);
    }

    /// A truncated sync does not wait: nothing was recorded as missing.
    #[tokio::test]
    async fn sync_events_report_sharing_and_invalidate() {
        use std::time::SystemTime;

        use iroh_docs::engine::{Origin, SyncEvent};

        let namespace = NamespaceId::default();
        let (senders, _queue, mut events_rx, _waiting) = dispatch();
        let mut batch = Batch::default();
        let mut pending = HashMap::new();

        handle_event(
            &LiveEvent::SyncFinished(SyncEvent {
                peer: SecretKey::generate().public(),
                origin: Origin::Accept,
                started: SystemTime::now(),
                finished: SystemTime::now(),
                result: Err("test sync".to_string()),
            }),
            namespace,
            &senders,
            &mut batch,
            &mut pending,
        )
        .await;
        assert!(
            await_invalidation(&mut events_rx, namespace, Duration::from_secs(1)).await,
            "a finished peer sync invalidates the collection"
        );
    }
}
