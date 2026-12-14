//! Acquisition is owned at the catalog-entry/artifact boundary. No content
//! arrival events, child-hash waiters, or persisted readiness state are needed.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use futures::{stream, StreamExt};
use iroh_blobs::Hash;
use iroh_docs::{Entry, NamespaceId};
use tokio::sync::{mpsc, Notify, RwLock};
use tokio_util::sync::CancellationToken;

use super::{AppEvent, IndexQueue};
use crate::storage::{document_id_from_key, extraction_key_parts, Storage};

const CONCURRENT_ACQUISITIONS: usize = 4;

#[derive(Default)]
struct Pending {
    scan: bool,
    initial: Option<Vec<Entry>>,
    remote: HashMap<(Vec<u8>, Hash), Entry>,
}

/// One collection's transient acquisition requests, coalesced by key and hash.
#[derive(Clone, Default)]
pub(super) struct AcquisitionQueue {
    pending: Arc<Mutex<Pending>>,
    wake: Arc<Notify>,
}

impl AcquisitionQueue {
    pub(super) fn catalog(&self) {
        let mut pending = self.pending.lock().expect("acquisition queue poisoned");
        pending.scan = true;
        drop(pending);
        self.wake.notify_one();
    }

    pub(super) fn initial(&self, entries: Vec<Entry>) {
        self.pending
            .lock()
            .expect("acquisition queue poisoned")
            .initial = Some(entries);
        self.wake.notify_one();
    }

    pub(super) fn remote_entry(&self, entry: Entry) {
        self.pending
            .lock()
            .expect("acquisition queue poisoned")
            .remote
            .insert((entry.key().to_vec(), entry.content_hash()), entry);
        self.wake.notify_one();
    }

    async fn next(&self) -> Pending {
        loop {
            let wake = self.wake.notified();
            tokio::pin!(wake);
            let work =
                std::mem::take(&mut *self.pending.lock().expect("acquisition queue poisoned"));
            if work.scan || work.initial.is_some() || !work.remote.is_empty() {
                return work;
            }
            wake.await;
        }
    }
}

/// Acquire catalog requests until cancelled. Reconnect/startup request the
/// same pass; the library recognizes complete artifacts and resumes partials.
pub(super) async fn run(
    namespace: NamespaceId,
    storage: Arc<RwLock<Storage>>,
    queue: AcquisitionQueue,
    index: IndexQueue,
    events: mpsc::UnboundedSender<AppEvent>,
    cancel: CancellationToken,
) {
    loop {
        let work = tokio::select! {
            biased;
            _ = cancel.cancelled() => break,
            work = queue.next() => work,
        };
        let pass = async {
            let mut scanned = work.initial.unwrap_or_default();
            if work.scan {
                match storage.read().await.catalog_entries(namespace).await {
                    Ok(entries) => scanned = entries,
                    Err(_) => {
                        log::warn!("Catalog acquisition scan failed")
                    }
                }
            }
            // A scan can supply the same entry but cannot replace the
            // remote notification, even if the bytes were already cached.
            if !work.remote.is_empty() {
                scanned.retain(|entry| {
                    !work
                        .remote
                        .contains_key(&(entry.key().to_vec(), entry.content_hash()))
                });
            }
            let entries = work
                .remote
                .into_values()
                .map(|entry| (entry, true))
                .chain(scanned.into_iter().map(|entry| (entry, false)));
            stream::iter(entries)
                .for_each_concurrent(CONCURRENT_ACQUISITIONS, |(entry, remote)| {
                    acquire(namespace, &storage, &index, entry, remote)
                })
                .await;
            index.content_changed().await;
            let _ = events.send(AppEvent::CollectionInvalidated { namespace });
        };
        tokio::select! {
            biased;
            _ = cancel.cancelled() => break,
            () = pass => {}
        }
    }
}

async fn acquire(
    namespace: NamespaceId,
    storage: &RwLock<Storage>,
    index: &IndexQueue,
    entry: Entry,
    remote: bool,
) {
    let key = match std::str::from_utf8(entry.key()) {
        Ok(key) => key.to_string(),
        Err(_) => {
            log::error!("Invalid catalog key");
            return;
        }
    };
    match storage.read().await.acquire_entry(namespace, entry).await {
        Ok(acquired) if acquired || remote => {}
        // Verification already covers cached entries; this path handles arrivals.
        Ok(_) => return,
        Err(_) => {
            log::warn!("Published content acquisition failed");
            return;
        }
    }

    if let Some(id) = document_id_from_key(&key) {
        index.enqueue(namespace, id.to_string()).await;
    } else if let Some((id, root)) = extraction_key_parts(&key) {
        // Alternatives are shared in full but never replace the indexed default.
        match storage.read().await.document_head(namespace, id).await {
            Ok(Some(head)) if head.revision() == Some(root) => {
                index.enqueue(namespace, id.to_string()).await;
            }
            Ok(_) => {}
            Err(_) => log::warn!("Cannot read shared selection"),
        }
    }
}
