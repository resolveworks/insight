//! Observe catalog changes and collection peers, never individual blob arrivals.

use futures::StreamExt;
use iroh_docs::NamespaceId;
use std::sync::Arc;
use tokio::sync::{mpsc, RwLock};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::acquisition::{self, AcquisitionQueue};
use super::{AppEvent, IndexQueue};
use crate::storage::{document_id_from_key, LastSyncSummary, LiveEvent, Storage};

pub(super) struct CollectionWatcher {
    cancel: CancellationToken,
    acquisition: AcquisitionQueue,
    task: JoinHandle<anyhow::Result<()>>,
}

impl CollectionWatcher {
    pub(super) async fn spawn(
        namespace: NamespaceId,
        storage: Arc<RwLock<Storage>>,
        index: IndexQueue,
        events: mpsc::UnboundedSender<AppEvent>,
        cancel: CancellationToken,
    ) -> anyhow::Result<Self> {
        let (doc, mut stream) = storage.read().await.subscribe(namespace).await?;
        let sharing = storage.read().await.sharing().clone();
        let acquisition = AcquisitionQueue::default();
        let work = acquisition.clone();
        let stop = cancel.clone();
        let task = tokio::spawn(async move {
            let acquire = tokio::spawn(acquisition::run(
                namespace,
                storage,
                work.clone(),
                index.clone(),
                events.clone(),
                stop.child_token(),
            ));
            loop {
                let event = tokio::select! {
                    biased;
                    _ = stop.cancelled() => break,
                    event = stream.next() => event,
                };
                let Some(event) = event else {
                    index.observation_failed(namespace).await;
                    break;
                };
                let event = match event {
                    Ok(event) => event,
                    Err(_) => {
                        log::warn!("Collection event failed");
                        index.observation_failed(namespace).await;
                        continue;
                    }
                };
                match event {
                    // An insert may have committed even if the operation that
                    // published it subsequently failed during flush or close.
                    LiveEvent::InsertLocal { entry } => {
                        index.content_changed().await;
                        if let Some(id) = std::str::from_utf8(entry.key())
                            .ok()
                            .and_then(document_id_from_key)
                        {
                            index.enqueue(namespace, id.to_owned()).await;
                        }
                    }
                    LiveEvent::InsertRemote { entry, .. } => {
                        if let Some(id) = std::str::from_utf8(entry.key())
                            .ok()
                            .and_then(document_id_from_key)
                        {
                            // A new winning entry can make the old row stale
                            // before its replacement bytes can be fetched.
                            index.enqueue(namespace, id.to_string()).await;
                        }
                        work.remote_entry(entry);
                    }
                    LiveEvent::NeighborUp(peer) => {
                        sharing.peer_connected(namespace, peer).await;
                        let _ = events.send(AppEvent::SharingStatusChanged {
                            namespace: Some(namespace),
                        });
                        work.catalog();
                    }
                    LiveEvent::NeighborDown(peer) => {
                        sharing.peer_disconnected(namespace, peer).await;
                        let _ = events.send(AppEvent::SharingStatusChanged {
                            namespace: Some(namespace),
                        });
                    }
                    LiveEvent::SyncFinished(event) => {
                        let summary = match event.result {
                            Ok(details) => LastSyncSummary {
                                peer: event.peer.fmt_short().to_string(),
                                finished_at: chrono::DateTime::<chrono::Utc>::from(event.finished),
                                entries_received: details.entries_received,
                                entries_sent: details.entries_sent,
                                error: None,
                            },
                            Err(error) => LastSyncSummary {
                                peer: event.peer.fmt_short().to_string(),
                                finished_at: chrono::DateTime::<chrono::Utc>::from(event.finished),
                                entries_received: 0,
                                entries_sent: 0,
                                error: Some(error),
                            },
                        };
                        sharing.sync_finished(namespace, summary).await;
                        let _ = events.send(AppEvent::SharingStatusChanged {
                            namespace: Some(namespace),
                        });
                        // Retry failed acquisitions with the now-known peers.
                        work.catalog();
                    }
                    // A raw root arriving says nothing about its children.
                    _ => {}
                }
            }
            // An unread subscription can block the replica actor on insert,
            // preventing it from handling our close request.
            drop(stream);
            stop.cancel();
            let joined = acquire.await;
            let closed = doc.close().await;
            joined?;
            closed
        });
        Ok(Self {
            cancel,
            acquisition,
            task,
        })
    }

    pub(super) fn is_finished(&self) -> bool {
        self.task.is_finished() || self.cancel.is_cancelled()
    }

    pub(super) fn initial_catalog(&self, entries: Vec<iroh_docs::Entry>) {
        self.acquisition.initial(entries);
    }

    pub(super) fn acquire_catalog(&self) {
        self.acquisition.catalog();
    }

    pub(super) async fn shutdown(self) -> anyhow::Result<()> {
        self.cancel.cancel();
        self.task.await?
    }
}
