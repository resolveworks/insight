//! Local extraction, whole-artifact acquisition, and disposable indexing.
//!
//! Only import and explicit extraction creation invoke a parser. Startup
//! resumes acquisition; peer changes reconcile search against the catalog.

mod acquisition;
mod admission;
mod batches;
mod coverage;
mod imports;
mod index_queue;
mod progress;
mod types;
mod watcher;
mod workers;

pub use batches::BatchReport;
pub use imports::{FailedFile, ImportReport, ImportedFile};
pub use index_queue::IndexQueue;
pub use progress::{
    ImportProgress, PipelineProgress, ProgressTracker, ReadingProgress, SearchCoverage, SearchState,
};
pub use types::IndexJob;

use std::collections::HashSet;
use std::sync::Arc;

use futures::{future::join_all, StreamExt};
use iroh::Watcher;
use iroh_docs::NamespaceId;
use tokio::sync::{mpsc, Mutex, RwLock};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::config::SettingsFile;
use crate::search::IndexWorkerHandle;
use crate::storage::Storage;
use admission::LocalOperations;
use imports::ImportAdmission;
use watcher::CollectionWatcher;

/// Events the pipeline surfaces to the application layer.
#[derive(Debug, Clone)]
pub enum AppEvent {
    /// Current live operation counters.
    Progress(PipelineProgress),
    /// A peer changed collection data; readers must re-read storage.
    CollectionInvalidated {
        /// The collection that changed.
        namespace: NamespaceId,
    },
    /// Collection sharing or device reachability changed.
    SharingStatusChanged {
        /// A collection, or `None` for device reachability.
        namespace: Option<NamespaceId>,
    },
}

/// Owns local operations, collection acquisition tasks, and indexing.
pub struct Pipeline {
    storage: Arc<RwLock<Storage>>,
    settings: Arc<SettingsFile>,
    index_queue: IndexQueue,
    index_worker: IndexWorkerHandle,
    // Serializes observing storage and writing the result, not queue admission.
    index_lane: Arc<Mutex<()>>,
    watchers: RwLock<std::collections::HashMap<NamespaceId, CollectionWatcher>>,
    progress: ProgressTracker,
    events: mpsc::UnboundedSender<AppEvent>,
    operations: LocalOperations,
    imports: ImportAdmission,
    local_cancel: CancellationToken,
    cancel: CancellationToken,
    // Held across joins so concurrent shutdowns all wait for the drain.
    tasks: Mutex<Vec<JoinHandle<()>>>,
}

impl Pipeline {
    /// Start indexing and network-state observation.
    pub fn new(
        storage: Arc<RwLock<Storage>>,
        index_worker: IndexWorkerHandle,
        settings: Arc<SettingsFile>,
    ) -> (Self, mpsc::UnboundedReceiver<AppEvent>) {
        let (events, events_rx) = mpsc::unbounded_channel();
        let cancel = CancellationToken::new();
        let local_cancel = cancel.child_token();
        let operations = LocalOperations::new(local_cancel.clone());
        let progress = ProgressTracker::new(events.clone(), cancel.child_token());
        let index_queue = IndexQueue::new(progress.clone());
        let index_lane = Arc::new(Mutex::new(()));
        let relay =
            spawn_relay_watcher(storage.clone(), events.clone(), local_cancel.child_token());
        let index = workers::spawn_index_worker(
            index_queue.clone(),
            storage.clone(),
            index_worker.clone(),
            index_lane.clone(),
            progress.clone(),
            cancel.child_token(),
        );
        (
            Self {
                storage,
                settings,
                index_queue,
                index_worker,
                index_lane,
                watchers: RwLock::new(std::collections::HashMap::new()),
                progress,
                events,
                operations,
                imports: ImportAdmission::default(),
                local_cancel,
                cancel,
                tasks: Mutex::new(vec![relay, index]),
            },
            events_rx,
        )
    }

    /// Mark existing catalogs unverified before the first desktop read, even
    /// though subscription and verification run after the app opens.
    pub(crate) async fn checking(&self, namespace: NamespaceId) {
        self.progress
            .update_search(&namespace.to_string(), |s| {
                s.scanning = true;
                s.unavailable = self.index_worker.index().is_none();
            })
            .await;
    }

    pub(crate) async fn scan_failed(&self) {
        self.progress.scan_failed().await;
    }

    /// Subscribe before sync starts. Joining again also verifies existing rows.
    pub async fn watch(&self, namespace: NamespaceId) -> anyhow::Result<()> {
        let ids = self.index_worker.index().and_then(|index| {
            crate::search::indexed_document_ids(index, &namespace.to_string()).ok()
        });
        self.watch_and_verify(namespace, ids).await
    }

    /// The startup caller enumerates milli once across all collections. The
    /// iroh scan also seeds acquisition, but local search never waits on peers.
    pub(crate) async fn watch_and_verify(
        &self,
        namespace: NamespaceId,
        indexed: Option<HashSet<String>>,
    ) -> anyhow::Result<()> {
        self.checking(namespace).await;
        let mut watchers = self.watchers.write().await;
        anyhow::ensure!(
            !self.local_cancel.is_cancelled(),
            "the pipeline is shutting down"
        );
        if watchers
            .get(&namespace)
            .is_some_and(CollectionWatcher::is_finished)
        {
            let watcher = watchers.remove(&namespace).expect("finished watcher");
            let _ = watcher.shutdown().await;
        }
        let collection = namespace.to_string();
        self.progress
            .update_search(&collection, |s| s.observing_failed = false)
            .await;
        let observation = async {
            if let std::collections::hash_map::Entry::Vacant(slot) = watchers.entry(namespace) {
                self.index_queue.open_collection(namespace).await;
                let watcher = CollectionWatcher::spawn(
                    namespace,
                    self.storage.clone(),
                    self.index_queue.clone(),
                    self.events.clone(),
                    self.cancel.child_token(),
                )
                .await?;
                if let Err(error) = self.operations.open_collection(namespace) {
                    watcher.shutdown().await?;
                    return Err(error);
                }
                slot.insert(watcher);
            }
            Ok(())
        }
        .await;
        let mut failed = indexed.is_none();
        let mut ids = indexed.unwrap_or_default();
        match self.storage.read().await.catalog_entries(namespace).await {
            Ok(entries) => {
                for entry in &entries {
                    let Ok(key) = std::str::from_utf8(entry.key()) else {
                        failed = true;
                        continue;
                    };
                    if let Some(id) = key.strip_prefix(crate::storage::DOC_PREFIX) {
                        ids.insert(id.to_owned());
                    }
                }
                if let Some(watcher) = watchers.get(&namespace) {
                    watcher.initial_catalog(entries);
                }
            }
            Err(_) => {
                log::error!("Unable to verify all collection members");
                failed = true;
            }
        }
        // Scan results are identities only: a concurrent update cannot be
        // overwritten by an old snapshot, including when removing extra rows.
        if self.index_worker.index().is_some() {
            for id in ids {
                self.index_queue.enqueue(namespace, id).await;
            }
        }
        self.progress
            .update_search(&collection, |s| {
                s.scanning = false;
                s.scan_failed = failed;
                s.observing_failed |= observation.is_err();
            })
            .await;
        observation
    }

    /// Close collection admission and settle publications, acquisition and
    /// index writes before the caller removes storage or index records.
    pub async fn unwatch(&self, namespace_id: &NamespaceId) -> anyhow::Result<()> {
        let closed = self.operations.close_collection(*namespace_id);
        let watcher = self.watchers.write().await.remove(namespace_id);
        let (stopped, (), ()) = tokio::join!(
            async {
                if let Some(watcher) = watcher {
                    watcher.shutdown().await?;
                }
                Ok::<_, anyhow::Error>(())
            },
            self.index_queue.close_collection(*namespace_id),
            closed.wait(),
        );
        stopped?;
        self.progress
            .forget_collection(&namespace_id.to_string())
            .await;
        Ok(())
    }

    /// Change the shared default and reconcile this source's disposable index.
    pub async fn select_extraction(
        &self,
        namespace_id: NamespaceId,
        document_id: &str,
        extraction: &str,
    ) -> anyhow::Result<()> {
        let _operation = self.operations.enter(namespace_id)?;
        let result = self
            .storage
            .read()
            .await
            .select_extraction(namespace_id, document_id, extraction)
            .await;
        self.index_queue
            .enqueue(namespace_id, document_id.to_string())
            .await;
        self.index_queue.content_changed().await;
        result
    }

    /// Request ordinary catalog acquisition on an already watched collection.
    pub(crate) async fn acquire_catalog(&self, namespace_id: NamespaceId) {
        if let Some(watcher) = self.watchers.read().await.get(&namespace_id) {
            watcher.acquire_catalog();
        }
    }

    /// Hide a retained source and update its catalog row before returning.
    pub async fn trash_document(
        self: &Arc<Self>,
        namespace: NamespaceId,
        id: &str,
    ) -> anyhow::Result<()> {
        self.change_membership(namespace, id, true).await
    }

    /// Restore a source and update its catalog row without invoking a parser.
    pub async fn restore_document(
        self: &Arc<Self>,
        namespace: NamespaceId,
        id: &str,
    ) -> anyhow::Result<()> {
        self.change_membership(namespace, id, false).await
    }

    async fn change_membership(
        self: &Arc<Self>,
        namespace: NamespaceId,
        id: &str,
        trash: bool,
    ) -> anyhow::Result<()> {
        // As with batch trash, dropping a command future cannot abandon a
        // publication, its index handoff, or pending progress accounting.
        let operation = self.operations.enter(namespace)?;
        let pipeline = self.clone();
        let id = id.to_owned();
        tokio::spawn(async move {
            let _operation = operation;
            let storage = pipeline.storage.read().await;
            let result = if trash {
                storage.trash_document(namespace, &id).await
            } else {
                storage.restore_document(namespace, &id).await
            };
            drop(storage);
            if result.is_ok() {
                pipeline.update_membership_catalog(namespace, &[&id]).await;
            } else {
                // A flush or close error may follow a committed publication.
                pipeline.index_queue.enqueue(namespace, id).await;
            }
            pipeline.index_queue.content_changed().await;
            result
        })
        .await?
    }

    async fn update_membership_catalog(&self, namespace_id: NamespaceId, document_ids: &[&str]) {
        if document_ids.is_empty() {
            return;
        }
        self.progress
            .update_search(&namespace_id.to_string(), |s| {
                s.pending += document_ids.len()
            })
            .await;
        let _lane = self.index_lane.lock().await;
        workers::reconcile(
            &self.storage,
            &self.index_worker,
            &self.progress,
            namespace_id,
            document_ids,
            Some(&self.index_queue),
        )
        .await;
    }

    /// Current search coverage for the collection on this device.
    pub async fn search_coverage(&self, collection_id: &str) -> SearchCoverage {
        self.get_progress(collection_id)
            .await
            .map(|p| p.search)
            .unwrap_or_default()
    }

    /// A storage check contradicted an index result. Refresh the winning row.
    pub(crate) async fn stale_result(&self, namespace: NamespaceId, id: &str) {
        self.index_queue.enqueue(namespace, id.to_owned()).await;
    }

    /// Current collection progress.
    pub async fn get_progress(&self, collection_id: &str) -> Option<PipelineProgress> {
        self.progress.get(collection_id).await
    }

    /// Progress for collections with active work or retained import results.
    pub async fn get_all_progress(&self) -> Vec<PipelineProgress> {
        self.progress.get_all_active().await
    }

    /// Retained failures for the collection's current or latest import period.
    pub async fn get_import_failures(&self, collection_id: &str) -> Vec<FailedFile> {
        self.progress.import_failures(collection_id).await
    }

    /// Stop admitting local operations and cancel those waiting to publish.
    pub(crate) fn stop_local_operations(&self) {
        self.local_cancel.cancel();
    }

    /// Stop producers, then drain accepted indexing while storage is still open.
    pub async fn shutdown_and_join(&self) -> anyhow::Result<()> {
        let mut tasks = self.tasks.lock().await;
        if tasks.is_empty() {
            return Ok(());
        }
        // A publication already in progress is allowed to enqueue its result.
        self.stop_local_operations();
        self.operations.drain().await;
        let watchers = std::mem::take(&mut *self.watchers.write().await);
        let stopped = join_all(watchers.into_values().map(CollectionWatcher::shutdown)).await;

        // Closing the queue ends the worker only when empty. Cancelling the
        // pipeline here would interrupt even a partially committed batch.
        self.index_queue.close().await;
        let mut result = stopped.into_iter().collect::<anyhow::Result<()>>();
        while let Some(task) = tasks.last_mut() {
            result = result.and(task.await.map_err(Into::into));
            tasks.pop();
        }
        self.cancel.cancel();
        result.and(self.progress.shutdown().await)
    }
}

impl Drop for Pipeline {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

fn spawn_relay_watcher(
    storage: Arc<RwLock<Storage>>,
    events: mpsc::UnboundedSender<AppEvent>,
    cancel: CancellationToken,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let statuses = storage
            .read()
            .await
            .home_relay_status()
            .stream_updates_only();
        tokio::pin!(statuses);
        loop {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => break,
                status = statuses.next() => {
                    if status.is_none() || events.send(AppEvent::SharingStatusChanged { namespace: None }).is_err() {
                        break;
                    }
                }
            }
        }
    })
}
