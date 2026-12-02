//! Fetching the collection content this peer is missing.
//!
//! A peer can hold a document's keys long before, or long after, it holds the
//! content behind them: a download interrupted by a restart, a metadata burst
//! that arrived before its blobs, or a figure that finished after the evidence.
//! The collection's own entries are the durable list of what that content is —
//! every `blob/` entry names exactly one blob — so a restart needs no job
//! database and no reannouncement from the peer that published the bytes.
//!
//! Recovery is event-driven, not a poll. There are two kinds of request:
//!
//! - a *scan* asks for one lightweight pass over a collection's entries. It is
//!   what startup, a peer joining live sync and a finished sync ask for, and it
//!   is coalesced to at most one pending scan per collection, however many
//!   events arrived in the burst.
//! - a *content* request names the exact hashes some document started waiting
//!   for. Registering a wait never scans the collection: the work is grouped by
//!   hash, deduplicated, and fetched a few at a time, so a burst of new waits
//!   costs one pass over the hashes they named, not one collection scan each.
//!
//! Only a scan reads the collection's lightweight entries once and checks each
//! named blob's local status; it does not read record bodies, evidence text or
//! image bytes, and it stays inside a single collection. That scan is the cost
//! of recovering from keys alone — there is no durable list of what is missing,
//! because the entries already are one.
//!
//! Unwatching a collection forgets its recovery state: queued scans and hash
//! requests are removed, an active pass is cancelled, and the caller waits for
//! it to finish before closing the collection. Recovery can therefore never
//! reopen a deleted namespace or race `drop_doc` with a replica it still holds.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex as StdMutex};

use futures::{stream, StreamExt};
use iroh_blobs::Hash;
use iroh_docs::NamespaceId;
use tokio::sync::mpsc;
use tokio::sync::{watch, Mutex, Notify, RwLock};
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

/// One collection's recovery work, coalesced rather than queued one per event.
#[derive(Clone, Default)]
pub(crate) struct RecoveryQueue {
    shared: Arc<RecoveryShared>,
}

#[derive(Default)]
struct RecoveryShared {
    pending: StdMutex<PendingWork>,
    /// Wakes the recovery task when pending work changes.
    wake: Notify,
}

#[derive(Default)]
struct PendingWork {
    /// Collections asking for one full lightweight pass.
    scans: HashSet<NamespaceId>,
    /// Exact content requests, grouped by collection and deduplicated by hash.
    hashes: HashMap<NamespaceId, HashSet<Hash>>,
    /// Collections whose recovery was forgotten by an unwatch. A forgotten
    /// collection stays forgotten until it is watched again, so a stale wait
    /// cannot bring a deleted namespace back.
    forgotten: HashSet<NamespaceId>,
    /// The pass running now, if any.
    active: Option<ActivePass>,
}

struct ActivePass {
    namespace: NamespaceId,
    cancel: CancellationToken,
    done: watch::Receiver<bool>,
}

/// One unit of recovery work taken from [`RecoveryQueue`].
#[derive(Clone)]
enum RecoveryWork {
    /// Reconcile a collection's entries against local blob status.
    Scan(NamespaceId),
    /// Fetch exactly these hashes for a collection.
    Hashes(NamespaceId, Vec<Hash>),
}

impl RecoveryWork {
    fn namespace(&self) -> NamespaceId {
        match self {
            Self::Scan(namespace) | Self::Hashes(namespace, _) => *namespace,
        }
    }
}

/// A pass the recovery task is executing, and the signals that end it.
struct RecoveryPass {
    work: RecoveryWork,
    /// Cancelled when the whole recovery task stops or an unwatch cancels this
    /// collection's pass.
    cancel: CancellationToken,
    /// Signals the pass as finished, including when it is cancelled.
    done: watch::Sender<bool>,
}

impl RecoveryQueue {
    /// Ask for one full lightweight pass over `namespace`.
    ///
    /// A scan already pending absorbs this request, so a sync burst produces
    /// one pass rather than one per event.
    pub(crate) fn request_scan(&self, namespace: NamespaceId) {
        let mut pending = self.shared.pending.lock().expect("recovery queue poisoned");
        if pending.forgotten.contains(&namespace) {
            return;
        }
        // A full pass covers every exact hash request for the same collection.
        pending.hashes.remove(&namespace);
        let inserted = pending.scans.insert(namespace);
        drop(pending);
        if inserted {
            self.shared.wake.notify_one();
        }
    }

    /// Watch `namespace` again, clearing a previous unwatch's suppression.
    ///
    /// Watching asks for the same startup pass as a reconnect: the collection's
    /// entries are reconciled against local content.
    pub(crate) fn reset(&self, namespace: NamespaceId) {
        let mut pending = self.shared.pending.lock().expect("recovery queue poisoned");
        pending.forgotten.remove(&namespace);
        pending.hashes.remove(&namespace);
        pending.scans.insert(namespace);
        drop(pending);
        self.shared.wake.notify_one();
    }

    /// Record that a document needs exactly `hashes`' content.
    ///
    /// Requests are grouped by collection and hash, so repeated waits for the
    /// same blob cost one fetch. A pending scan already covers them, and a
    /// forgotten collection ignores them until it is watched again.
    pub(crate) fn request_hashes(
        &self,
        namespace: NamespaceId,
        hashes: impl IntoIterator<Item = Hash>,
    ) {
        let mut pending = self.shared.pending.lock().expect("recovery queue poisoned");
        if pending.forgotten.contains(&namespace) || pending.scans.contains(&namespace) {
            return;
        }
        let mut added = false;
        let entry = pending.hashes.entry(namespace).or_default();
        for hash in hashes {
            added |= entry.insert(hash);
        }
        if entry.is_empty() {
            pending.hashes.remove(&namespace);
        }
        drop(pending);
        if added {
            self.shared.wake.notify_one();
        }
    }

    /// Forget a collection: remove its queued work, cancel an active pass and
    /// wait for that pass to finish.
    ///
    /// The caller may close or delete the collection as soon as this returns:
    /// no recovery pass for it is running, and none can start from work queued
    /// before the unwatch.
    pub(crate) async fn forget(&self, namespace: NamespaceId) {
        let done = {
            let mut pending = self.shared.pending.lock().expect("recovery queue poisoned");
            pending.forgotten.insert(namespace);
            pending.scans.remove(&namespace);
            pending.hashes.remove(&namespace);
            match &pending.active {
                Some(active) if active.namespace == namespace => {
                    active.cancel.cancel();
                    Some(active.done.clone())
                }
                _ => None,
            }
        };
        if let Some(mut done) = done {
            let _ = done.wait_for(|finished| *finished).await;
        }
    }

    /// Take the next pass, waiting until there is work or recovery stops.
    async fn next(&self, cancel: &CancellationToken) -> Option<RecoveryPass> {
        loop {
            if cancel.is_cancelled() {
                return None;
            }
            // Register interest before reading the queue, so a request that
            // arrives between the check and the wait still wakes this task.
            let wake = self.shared.wake.notified();
            tokio::pin!(wake);

            {
                let mut pending = self.shared.pending.lock().expect("recovery queue poisoned");
                let work = if let Some(namespace) = pending.scans.iter().next().copied() {
                    pending.scans.remove(&namespace);
                    Some(RecoveryWork::Scan(namespace))
                } else if let Some(namespace) = pending
                    .hashes
                    .iter()
                    .find(|(_, hashes)| !hashes.is_empty())
                    .map(|(namespace, _)| *namespace)
                {
                    let hashes = pending.hashes.remove(&namespace).unwrap_or_default();
                    Some(RecoveryWork::Hashes(
                        namespace,
                        hashes.into_iter().collect(),
                    ))
                } else {
                    None
                };

                if let Some(work) = work {
                    // Record the active pass under the same lock that removed
                    // its work: an unwatch either sees the pass and cancels it,
                    // or runs before it was taken and suppresses it entirely.
                    let namespace = work.namespace();
                    let pass_cancel = cancel.child_token();
                    let (done, done_rx) = watch::channel(false);
                    pending.active = Some(ActivePass {
                        namespace,
                        cancel: pass_cancel.clone(),
                        done: done_rx,
                    });
                    return Some(RecoveryPass {
                        work,
                        cancel: pass_cancel,
                        done,
                    });
                }
            }

            tokio::select! {
                biased;
                _ = cancel.cancelled() => return None,
                _ = &mut wake => {}
            }
        }
    }

    /// Mark the pass finished and release an [`Self::forget`] waiting on it.
    fn finish(&self, pass: RecoveryPass) {
        {
            let mut pending = self.shared.pending.lock().expect("recovery queue poisoned");
            pending.active = None;
        }
        let _ = pass.done.send(true);
    }
}

/// Fetches the collection content this peer is missing, on request.
pub(crate) struct ContentRecovery {
    queue: RecoveryQueue,
    cancel: CancellationToken,
    task: Mutex<Option<JoinHandle<()>>>,
}

impl ContentRecovery {
    /// Start the recovery task.
    ///
    /// It does nothing until work is requested, so a peer that has nothing to
    /// recover runs no work at all.
    pub(crate) fn spawn(
        storage: Arc<RwLock<Storage>>,
        jobs: RecoveryJobs,
        queue: RecoveryQueue,
        cancel: CancellationToken,
    ) -> Self {
        let task_queue = queue.clone();
        let task_cancel = cancel.clone();
        let task = tokio::spawn(async move {
            run(storage, jobs, task_queue, task_cancel).await;
        });

        Self {
            queue,
            cancel,
            task: Mutex::new(Some(task)),
        }
    }

    /// The queue new waits and reconnects record their requests in.
    pub(crate) fn queue(&self) -> RecoveryQueue {
        self.queue.clone()
    }

    /// Ask for a full lightweight pass over a collection.
    pub(crate) fn request_scan(&self, namespace_id: NamespaceId) {
        self.queue.request_scan(namespace_id);
    }

    /// Watch a collection again and reconcile its content.
    pub(crate) fn reset(&self, namespace_id: NamespaceId) {
        self.queue.reset(namespace_id);
    }

    /// Forget a collection and wait for its active pass to stop.
    pub(crate) async fn forget(&self, namespace_id: NamespaceId) {
        self.queue.forget(namespace_id).await;
    }

    /// Stop recovering and wait for the task to finish.
    ///
    /// A download in flight is abandoned rather than completed: the content it
    /// was fetching is still named by the collection's entries, so a later
    /// start asks for it again.
    pub(crate) async fn shutdown(&self) -> anyhow::Result<()> {
        self.cancel.cancel();
        let mut task = self.task.lock().await;
        if let Some(task) = task.take() {
            task.await
                .map_err(|error| anyhow::anyhow!("content recovery task failed: {error}"))?;
        }
        Ok(())
    }
}

/// Recover collections as they are requested, one pass at a time.
async fn run(
    storage: Arc<RwLock<Storage>>,
    jobs: RecoveryJobs,
    queue: RecoveryQueue,
    cancel: CancellationToken,
) {
    tracing::debug!("Content recovery started");

    while let Some(pass) = queue.next(&cancel).await {
        let result = tokio::select! {
            biased;
            _ = pass.cancel.cancelled() => Ok(()),
            result = async {
                match &pass.work {
                    RecoveryWork::Scan(namespace) => recover_scan(&storage, &jobs, *namespace, &pass.cancel).await,
                    RecoveryWork::Hashes(namespace, hashes) => recover_hashes(&storage, &jobs, *namespace, hashes, &pass.cancel).await,
                }
            } => result,
        };
        let cancelled = cancel.is_cancelled() || pass.cancel.is_cancelled();
        queue.finish(pass);
        if let Err(error) = result {
            if !cancelled {
                tracing::warn!(
                    error = %error,
                    "Failed to recover the collection's missing content"
                );
            }
        }
    }

    tracing::debug!("Content recovery stopped");
}

/// One full lightweight pass over a collection's entries.
async fn recover_scan(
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
    if cancel.is_cancelled() {
        return Ok(());
    }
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

    let fetched = fetch_hashes(storage, &peers, missing, cancel).await;

    // Every document waiting on one of these hashes is released exactly now:
    // the wait was the document's statement that this content is what it needs.
    let mut touched = HashSet::new();
    release(jobs, namespace_id, &fetched, &mut touched).await;

    // Waits whose content is already complete are released too: a pass is also
    // how a peer notices that the content it was told to wait for arrived
    // before the wait was registered.
    for hash in jobs.waiting.hashes_for(namespace_id).await {
        if storage.read().await.blob_available(&hash.to_hex()).await? {
            release(jobs, namespace_id, &[hash], &mut touched).await;
        }
    }

    if fetched.is_empty() && touched.is_empty() {
        return Ok(());
    }
    finish_release(storage, jobs, namespace_id, touched).await;
    Ok(())
}

/// One pass for exactly the hashes registered waits named.
async fn recover_hashes(
    storage: &RwLock<Storage>,
    jobs: &RecoveryJobs,
    namespace_id: NamespaceId,
    hashes: &[Hash],
    cancel: &CancellationToken,
) -> anyhow::Result<()> {
    let peers = storage.read().await.content_peers(namespace_id).await?;

    let mut available = Vec::new();
    let mut missing = Vec::new();
    for hash in hashes {
        if storage.read().await.blob_available(&hash.to_hex()).await? {
            available.push(*hash);
        } else {
            missing.push(*hash);
        }
    }
    tracing::debug!(
        namespace = %namespace_id,
        blobs = missing.len(),
        "Recovering content the collection's waits named"
    );

    let fetched = fetch_hashes(storage, &peers, missing, cancel).await;
    let mut touched = HashSet::new();
    release(jobs, namespace_id, &available, &mut touched).await;
    release(jobs, namespace_id, &fetched, &mut touched).await;
    if !touched.is_empty() {
        finish_release(storage, jobs, namespace_id, touched).await;
    }
    Ok(())
}

/// Fetch `hashes` from `peers`, a few at a time, stopping when cancelled.
async fn fetch_hashes(
    storage: &RwLock<Storage>,
    peers: &[iroh::EndpointId],
    hashes: Vec<Hash>,
    cancel: &CancellationToken,
) -> Vec<Hash> {
    let mut fetched: Vec<Hash> = stream::iter(hashes)
        .map(|hash| {
            let peers = peers.to_vec();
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
    fetched
}

/// Release every document waiting on one of `hashes`.
async fn release(
    jobs: &RecoveryJobs,
    namespace_id: NamespaceId,
    hashes: &[Hash],
    touched: &mut HashSet<String>,
) {
    for hash in hashes {
        for document_id in jobs.waiting.release_in(namespace_id, *hash).await {
            touched.insert(document_id);
        }
    }
}

/// Schedule the released documents and tell readers that content arrived.
async fn finish_release(
    storage: &RwLock<Storage>,
    jobs: &RecoveryJobs,
    namespace_id: NamespaceId,
    touched: HashSet<String>,
) {
    if !touched.is_empty() {
        let touched: Vec<String> = touched.into_iter().collect();
        schedule_documents(storage, &jobs.extract, &jobs.index, namespace_id, &touched).await;
    }
    // Readers re-read: content that was missing can be opened now.
    let _ = jobs.events.send(AppEvent::CollectionInvalidated {
        namespace: namespace_id,
    });
}
