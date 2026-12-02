//! Acquisition is owned at the catalog-entry/artifact boundary. No content
//! arrival events, child-hash waiters, or persisted readiness state are needed.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use futures::{stream, StreamExt};
use iroh_docs::{Entry, NamespaceId};
use tokio::sync::{mpsc, Notify, RwLock};
use tokio_util::sync::CancellationToken;

use super::{AppEvent, IndexQueue};
use crate::storage::Storage;

const CONCURRENT_ACQUISITIONS: usize = 4;

#[derive(Default)]
struct Pending {
    scan: bool,
    entries: HashMap<Vec<u8>, Entry>,
}

/// One collection's transient acquisition requests, coalesced by catalog key.
#[derive(Clone, Default)]
pub(super) struct AcquisitionQueue {
    pending: Arc<Mutex<Pending>>,
    wake: Arc<Notify>,
}

impl AcquisitionQueue {
    pub(super) fn catalog(&self) {
        let mut pending = self.pending.lock().expect("acquisition queue poisoned");
        pending.scan = true;
        pending.entries.clear();
        drop(pending);
        self.wake.notify_one();
    }

    pub(super) fn entry(&self, entry: Entry) {
        let mut pending = self.pending.lock().expect("acquisition queue poisoned");
        if !pending.scan {
            pending.entries.insert(entry.key().to_vec(), entry);
        }
        drop(pending);
        self.wake.notify_one();
    }

    async fn next(&self) -> Pending {
        loop {
            let wake = self.wake.notified();
            tokio::pin!(wake);
            let work =
                std::mem::take(&mut *self.pending.lock().expect("acquisition queue poisoned"));
            if work.scan || !work.entries.is_empty() {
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
            let entries = if work.scan {
                storage.read().await.catalog_entries(namespace).await?
            } else {
                work.entries.into_values().collect()
            };
            stream::iter(entries)
                .for_each_concurrent(CONCURRENT_ACQUISITIONS, |entry| {
                    acquire(namespace, &storage, &index, entry)
                })
                .await;
            let _ = events.send(AppEvent::CollectionInvalidated { namespace });
            Ok::<_, anyhow::Error>(())
        };
        tokio::select! {
            biased;
            _ = cancel.cancelled() => break,
            result = pass => {
                if let Err(error) = result {
                    tracing::warn!(%namespace, %error, "Catalog acquisition failed");
                }
            }
        }
    }
}

async fn acquire(
    namespace: NamespaceId,
    storage: &RwLock<Storage>,
    index: &IndexQueue,
    entry: Entry,
) {
    let key = match std::str::from_utf8(entry.key()) {
        Ok(key) => key.to_string(),
        Err(error) => {
            tracing::error!(%namespace, %error, "Invalid catalog key");
            return;
        }
    };
    let result = storage.read().await.acquire_entry(namespace, entry).await;
    if let Err(error) = result {
        tracing::warn!(%namespace, %key, %error, "Published content acquisition failed");
        return;
    }

    if let Some(id) = key
        .strip_prefix("doc/")
        .or_else(|| key.strip_prefix("selection/"))
    {
        index.enqueue(namespace, id.to_string()).await;
    } else if let Some((id, root)) = key
        .strip_prefix("extraction/")
        .and_then(|key| key.split_once('/'))
    {
        // Alternatives are shared in full but never replace the indexed default.
        match storage.read().await.document_head(namespace, id).await {
            Ok(Some(head)) if head.revision() == Some(root) => {
                index.enqueue(namespace, id.to_string()).await;
            }
            Ok(_) => {}
            Err(error) => tracing::warn!(%namespace, %id, %error, "Cannot read shared selection"),
        }
    }
}
