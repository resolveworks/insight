//! Acquisition is owned at the catalog-entry/artifact boundary. No content
//! arrival events, child-hash waiters, or persisted readiness state are needed.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use futures::{stream, StreamExt};
use iroh::EndpointId;
use iroh_blobs::Hash;
use iroh_docs::{api::Doc, Entry};
use tokio::sync::{mpsc, Notify};
use tokio_util::{bytes::Bytes, sync::CancellationToken};

use super::{AppEvent, IndexQueue};
use crate::storage::{document_id_from_key, extraction_key_parts, Storage};

const CONCURRENT_ACQUISITIONS: usize = 4;

#[derive(Default)]
struct Pending {
    scan: bool,
    initial: Option<Vec<Entry>>,
    remote: HashMap<(Bytes, Hash), Entry>,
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
            .insert((entry.id().key_bytes(), entry.content_hash()), entry);
        self.wake.notify_one();
    }

    async fn next(&self) -> Pending {
        loop {
            let work =
                std::mem::take(&mut *self.pending.lock().expect("acquisition queue poisoned"));
            if work.scan || work.initial.is_some() || !work.remote.is_empty() {
                return work;
            }
            self.wake.notified().await;
        }
    }
}

/// Acquire catalog requests until cancelled. Reconnect/startup request the
/// same pass; the library recognizes complete artifacts and resumes partials.
pub(super) async fn run(
    doc: Doc,
    storage: Arc<Storage>,
    queue: AcquisitionQueue,
    index: IndexQueue,
    events: mpsc::UnboundedSender<AppEvent>,
    cancel: CancellationToken,
) {
    let namespace = doc.id();
    loop {
        let pass = async {
            let work = queue.next().await;
            let mut scanned = work.initial.unwrap_or_default();
            if work.scan {
                match Storage::catalog_on(&doc).await {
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
                        .contains_key(&(entry.id().key_bytes(), entry.content_hash()))
                });
            }
            let entries = work
                .remote
                .values()
                .map(|entry| (entry, true))
                .chain(scanned.iter().map(|entry| (entry, false)));
            // Records are independent. Revisions of one source must not race
            // to fetch the same original and resources. Passes never overlap.
            let mut records = Vec::new();
            let mut revisions: HashMap<_, Vec<_>> = HashMap::new();
            for (entry, remote) in entries {
                let Ok(key) = std::str::from_utf8(entry.key()) else {
                    log::error!("Invalid catalog key");
                    continue;
                };
                let item = (entry, remote, key);
                if let Some((source, _)) = extraction_key_parts(key) {
                    revisions.entry(source).or_default().push(item);
                } else {
                    records.push(item);
                }
            }
            let peers = storage.content_peers(&doc).await;
            let groups = records
                .iter()
                .map(std::slice::from_ref)
                .chain(revisions.values().map(Vec::as_slice));
            stream::iter(groups)
                .for_each_concurrent(CONCURRENT_ACQUISITIONS, |group| {
                    acquire(&doc, &storage, &index, &peers, group)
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
    doc: &Doc,
    storage: &Storage,
    index: &IndexQueue,
    peers: &[EndpointId],
    group: &[(&Entry, bool, &str)],
) {
    for &(entry, remote, key) in group {
        match storage.acquire_entry(entry, peers).await {
            Ok(acquired) if acquired || remote => {}
            // Verification already covers cached entries; this path handles arrivals.
            Ok(_) => continue,
            Err(_) => {
                log::warn!("Published content acquisition failed");
                continue;
            }
        }
        if let Some(id) = document_id_from_key(key) {
            index.enqueue(doc.id(), id.to_owned()).await;
        } else if let Some((id, root)) = extraction_key_parts(key) {
            // Alternatives are shared in full but never replace the indexed default.
            match storage.selection_on(doc, id).await {
                Ok(selection) if selection.revision() == Some(root) => {
                    index.enqueue(doc.id(), id.to_owned()).await;
                }
                Ok(_) => {}
                Err(_) => log::warn!("Cannot read shared selection"),
            }
        }
    }
}
