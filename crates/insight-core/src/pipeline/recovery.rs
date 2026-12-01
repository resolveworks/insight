//! Fetching the collection content this peer is missing.
//!
//! A peer can hold a document's keys long before, or long after, it holds the
//! content behind them: a download interrupted by a restart, a metadata burst
//! that arrived before its blobs, or a figure that finished after the evidence.
//! The collection's own entries are the durable list of what that content is —
//! every `blob/` entry names exactly one blob — so a restart needs no job
//! database and no reannouncement from the peer that published the bytes.
//!
//! Recovery is event-driven, not a poll. A pass is asked for after startup
//! reconciliation, when a peer joins a collection's live sync, when a sync
//! finishes, and whenever a document registers a wait for content it needs; a
//! pass asks the peers connected *now* for the blobs the collection names *and*
//! this peer does not have, coalesced by hash and fetched a few at a time.
//! Content that cannot be fetched stays missing and is asked for again at the
//! next event: a pass never spins, sleeps or retries on its own.
//!
//! One pass reads the collection's lightweight entries once and checks each
//! named blob's local status; it does not read record bodies, evidence text or
//! image bytes, and it stays inside a single collection. That scan is the cost
//! of recovering from keys alone — there is no durable list of what is missing,
//! because the entries already are one.

use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, Mutex};

use futures::{stream, StreamExt};
use iroh_blobs::Hash;
use iroh_docs::NamespaceId;
use tokio::sync::{mpsc, RwLock};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::storage::Storage;

use super::extract_queue::ExtractQueue;
use super::index_queue::IndexQueue;
use super::workers::WaitingContent;
use super::{schedule_documents, AppEvent};

/// How many blobs one pass fetches at a time.
///
/// Small on purpose: recovery competes with the downloads iroh-docs runs for
/// the same peers, and a collection's documents are recovered in the background
/// rather than before anything else can happen.
const RECOVERY_CONCURRENCY: usize = 4;

/// The queues a recovery pass hands released work to.
#[derive(Clone)]
pub(crate) struct RecoveryJobs {
    /// Extraction queue.
    pub(crate) extract: ExtractQueue,
    /// Index reconciliation queue.
    pub(crate) index: IndexQueue,
    /// Documents waiting for content.
    pub(crate) waiting: WaitingContent,
    /// Application events.
    pub(crate) events: mpsc::UnboundedSender<AppEvent>,
}

/// Fetches the collection content this peer is missing, on request.
pub(crate) struct ContentRecovery {
    trigger: mpsc::UnboundedSender<NamespaceId>,
    cancel: CancellationToken,
    task: Mutex<Option<JoinHandle<()>>>,
}

impl ContentRecovery {
    /// Start the recovery task.
    ///
    /// It does nothing until a collection is triggered, so a peer that has
    /// nothing to recover runs no work at all.
    pub(crate) fn spawn(
        storage: Arc<RwLock<Storage>>,
        jobs: RecoveryJobs,
        trigger: mpsc::UnboundedSender<NamespaceId>,
        triggers: mpsc::UnboundedReceiver<NamespaceId>,
        cancel: CancellationToken,
    ) -> Self {
        let task_cancel = cancel.clone();
        let task = tokio::spawn(async move {
            run(storage, jobs, triggers, task_cancel).await;
        });

        Self {
            trigger,
            cancel,
            task: Mutex::new(Some(task)),
        }
    }

    /// A sender that asks recovery to look at a collection.
    pub(crate) fn sender(&self) -> mpsc::UnboundedSender<NamespaceId> {
        self.trigger.clone()
    }

    /// Ask recovery to look at a collection again.
    pub(crate) fn trigger(&self, namespace_id: NamespaceId) {
        let _ = self.trigger.send(namespace_id);
    }

    /// Stop recovering and wait for the task to finish.
    ///
    /// A download in flight is abandoned rather than completed: the content it
    /// was fetching is still named by the collection's entries, so a later
    /// start asks for it again.
    pub(crate) async fn shutdown(&self) -> anyhow::Result<()> {
        self.cancel.cancel();
        let task = self
            .task
            .lock()
            .expect("recovery task lock poisoned")
            .take();
        if let Some(task) = task {
            task.await
                .map_err(|error| anyhow::anyhow!("content recovery task failed: {error}"))?;
        }
        Ok(())
    }
}

/// Recover collections as they are triggered, one at a time.
async fn run(
    storage: Arc<RwLock<Storage>>,
    jobs: RecoveryJobs,
    mut triggers: mpsc::UnboundedReceiver<NamespaceId>,
    cancel: CancellationToken,
) {
    tracing::debug!("Content recovery started");

    let mut queue: VecDeque<NamespaceId> = VecDeque::new();
    let mut queued: HashSet<NamespaceId> = HashSet::new();

    loop {
        // Triggers that arrived while the last collection was recovering are
        // coalesced: one pending pass per collection.
        while let Ok(namespace_id) = triggers.try_recv() {
            if queued.insert(namespace_id) {
                queue.push_back(namespace_id);
            }
        }

        let namespace_id = match queue.pop_front() {
            Some(namespace_id) => {
                queued.remove(&namespace_id);
                namespace_id
            }
            None => {
                let namespace_id = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => break,
                    namespace_id = triggers.recv() => match namespace_id {
                        Some(namespace_id) => namespace_id,
                        None => break,
                    },
                };
                if queued.insert(namespace_id) {
                    queue.push_back(namespace_id);
                }
                continue;
            }
        };

        if let Err(error) = recover_collection(&storage, &jobs, namespace_id, &cancel).await {
            if !cancel.is_cancelled() {
                tracing::warn!(
                    namespace = %namespace_id,
                    error = %error,
                    "Failed to recover the collection's missing content"
                );
            }
        }
    }

    tracing::debug!("Content recovery stopped");
}

/// One recovery pass over a collection.
async fn recover_collection(
    storage: &RwLock<Storage>,
    jobs: &RecoveryJobs,
    namespace_id: NamespaceId,
    cancel: &CancellationToken,
) -> anyhow::Result<()> {
    // Ask the peers that can serve this collection right now. With nobody to
    // ask there is nothing to fetch, and no reason to scan the collection: the
    // next neighbor or sync event triggers another pass.
    let peers = storage.read().await.content_peers(namespace_id).await?;
    if peers.is_empty() {
        tracing::debug!(
            namespace = %namespace_id,
            "No peer is connected to recover content from"
        );
        return Ok(());
    }

    let missing = storage.read().await.missing_content(namespace_id).await?;
    if missing.is_empty() {
        tracing::debug!(namespace = %namespace_id, "The collection's content is complete");
        return Ok(());
    }
    tracing::info!(
        namespace = %namespace_id,
        blobs = missing.len(),
        peers = peers.len(),
        "Recovering content the collection names but this peer does not hold"
    );

    let mut fetched: Vec<Hash> = stream::iter(missing)
        .map(|hash| {
            let peers = peers.clone();
            async move {
                let downloaded = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => return None,
                    downloaded = async {
                        let storage = storage.read().await;
                        storage.fetch_content(hash, &peers).await
                    } => downloaded,
                };
                match downloaded {
                    Ok(()) => Some(hash),
                    Err(error) => {
                        // The peer that has it may not be connected yet; the
                        // next neighbor or sync event asks again.
                        tracing::debug!(hash = %hash, error = %error, "Content is not available yet");
                        None
                    }
                }
            }
        })
        .buffer_unordered(RECOVERY_CONCURRENCY)
        .filter_map(|hash| async move { hash })
        .collect()
        .await;
    fetched.sort_unstable();

    // Every document waiting on one of these hashes is released exactly now:
    // the wait was the document's statement that this content is what it needs.
    let mut touched: HashSet<String> = HashSet::new();
    for hash in &fetched {
        for document_id in jobs.waiting.release_in(namespace_id, *hash).await {
            touched.insert(document_id);
        }
    }

    // Waits whose content is already complete are released too: a pass is also
    // how a peer notices that the content it was told to wait for is here.
    for hash in jobs.waiting.hashes_for(namespace_id).await {
        let available = storage.read().await.blob_available(&hash.to_hex()).await?;
        if !available {
            continue;
        }
        for document_id in jobs.waiting.release_in(namespace_id, hash).await {
            touched.insert(document_id);
        }
    }

    if fetched.is_empty() && touched.is_empty() {
        return Ok(());
    }

    let touched: Vec<String> = touched.into_iter().collect();
    if !touched.is_empty() {
        schedule_documents(storage, &jobs.extract, &jobs.index, namespace_id, &touched).await;
    }
    // Readers re-read: content that was missing can be opened now.
    let _ = jobs.events.send(AppEvent::CollectionInvalidated {
        namespace: namespace_id,
    });

    Ok(())
}
