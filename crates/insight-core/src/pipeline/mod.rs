//! Local extraction, whole-artifact acquisition, and disposable indexing.
//!
//! Only import and explicit extraction creation invoke a parser. Startup and
//! peer changes acquire finished publications and reconcile the selected root.

mod acquisition;
mod index_queue;
mod progress;
mod types;
mod watcher;
mod workers;

pub use index_queue::IndexQueue;
pub use progress::{PipelineProgress, ProgressTracker, StageProgress};
pub use types::{IndexJob, Stage};

use std::path::PathBuf;
use std::sync::Arc;

use futures::StreamExt;
use iroh::Watcher;
use iroh_docs::NamespaceId;
use tokio::sync::{mpsc, Mutex, RwLock};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::extraction::{extract, MAX_ORIGINAL_BYTES};
use crate::search::IndexWorkerHandle;
use crate::storage::Storage;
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

/// One completed import.
#[derive(Debug, Clone)]
pub struct ImportedFile {
    /// Imported path.
    pub path: PathBuf,
    /// Original content hash.
    pub document_id: String,
    /// Whether the source was already a collection member.
    pub duplicate: bool,
}

/// One local import failure; no unfinished document is published.
#[derive(Debug, Clone)]
pub struct FailedFile {
    /// Failed path.
    pub path: PathBuf,
    /// Failure explanation.
    pub message: String,
}

/// Per-file completed import outcomes.
#[derive(Debug, Clone, Default)]
pub struct ImportReport {
    /// Completed imports and existing members.
    pub imported: Vec<ImportedFile>,
    /// Local failures.
    pub failed: Vec<FailedFile>,
}

/// Owns local operations, collection acquisition tasks, and indexing.
pub struct Pipeline {
    storage: Arc<RwLock<Storage>>,
    index_queue: IndexQueue,
    watchers: RwLock<std::collections::HashMap<NamespaceId, CollectionWatcher>>,
    progress: ProgressTracker,
    events: mpsc::UnboundedSender<AppEvent>,
    // Xberg already parallelizes internally. Shutdown also waits on this lock
    // before allowing storage to close.
    local_operation: Mutex<()>,
    cancel: CancellationToken,
    tasks: std::sync::Mutex<Vec<JoinHandle<()>>>,
    shutdown: Mutex<bool>,
}

impl Pipeline {
    /// Start indexing and network-state observation.
    pub fn new(
        storage: Arc<RwLock<Storage>>,
        index_worker: IndexWorkerHandle,
    ) -> (Self, mpsc::UnboundedReceiver<AppEvent>) {
        let (events, events_rx) = mpsc::unbounded_channel();
        let cancel = CancellationToken::new();
        let progress = ProgressTracker::new(events.clone(), cancel.child_token());
        let index_queue = IndexQueue::new(progress.clone());
        let relay = spawn_relay_watcher(storage.clone(), events.clone(), cancel.child_token());
        let index = workers::spawn_index_worker(
            index_queue.clone(),
            storage.clone(),
            index_worker,
            progress.clone(),
            cancel.child_token(),
        );
        (
            Self {
                storage,
                index_queue,
                watchers: RwLock::new(std::collections::HashMap::new()),
                progress,
                events,
                local_operation: Mutex::new(()),
                cancel,
                tasks: std::sync::Mutex::new(vec![relay, index]),
                shutdown: Mutex::new(false),
            },
            events_rx,
        )
    }

    /// Subscribe before sync starts, then acquire the existing catalog.
    pub async fn watch(&self, namespace_id: NamespaceId) -> anyhow::Result<()> {
        let mut watchers = self.watchers.write().await;
        if watchers.contains_key(&namespace_id) {
            return Ok(());
        }
        let watcher = CollectionWatcher::spawn(
            namespace_id,
            self.storage.clone(),
            self.index_queue.clone(),
            self.events.clone(),
            self.cancel.child_token(),
        )
        .await?;
        watchers.insert(namespace_id, watcher);
        Ok(())
    }

    /// Cancel and join acquisition before collection deletion.
    pub async fn unwatch(&self, namespace_id: &NamespaceId) -> anyhow::Result<()> {
        let _local = self.local_operation.lock().await;
        if let Some(watcher) = self.watchers.write().await.remove(namespace_id) {
            watcher.shutdown().await?;
        }
        Ok(())
    }

    /// Store, extract and publish each source, reporting parser failures locally.
    pub async fn import_files(
        &self,
        namespace_id: NamespaceId,
        paths: Vec<PathBuf>,
    ) -> ImportReport {
        let _local = self.local_operation.lock().await;
        let mut report = ImportReport::default();
        for path in paths {
            match self.import_file(namespace_id, &path).await {
                Ok((document_id, duplicate)) => report.imported.push(ImportedFile {
                    path,
                    document_id,
                    duplicate,
                }),
                Err(error) => report.failed.push(FailedFile {
                    path,
                    message: error.to_string(),
                }),
            }
        }
        report
    }

    async fn import_file(
        &self,
        namespace_id: NamespaceId,
        path: &std::path::Path,
    ) -> anyhow::Result<(String, bool)> {
        anyhow::ensure!(!self.cancel.is_cancelled(), "the pipeline is shutting down");
        let collection = namespace_id.to_string();
        self.progress.enqueue(&collection, Stage::Store).await;
        self.progress.start(&collection, Stage::Store).await;
        let prepared = self
            .storage
            .read()
            .await
            .prepare_import(namespace_id, path)
            .await;
        let prepared = match prepared {
            Ok(prepared) => prepared,
            Err(error) => {
                self.progress.finish_err(&collection, Stage::Store).await;
                return Err(error);
            }
        };
        let document_id = prepared.document_id.clone();
        if prepared.duplicate {
            self.progress.finish_ok(&collection, Stage::Store).await;
            return Ok((document_id, true));
        }
        self.progress.enqueue(&collection, Stage::Extract).await;
        self.progress.finish_ok(&collection, Stage::Store).await;
        self.progress.start(&collection, Stage::Extract).await;
        let result = async {
            let extraction = self.extract_original(&document_id, &prepared.name).await?;
            let outcome = self
                .storage
                .read()
                .await
                .publish_import(namespace_id, prepared, extraction)
                .await?;
            self.index_queue
                .enqueue(namespace_id, document_id.clone())
                .await;
            Ok::<_, anyhow::Error>(outcome.duplicate)
        }
        .await;
        match result {
            Ok(duplicate) => {
                self.progress.finish_ok(&collection, Stage::Extract).await;
                Ok((document_id, duplicate))
            }
            Err(error) => {
                self.progress.finish_err(&collection, Stage::Extract).await;
                Err(error)
            }
        }
    }

    async fn extract_original(
        &self,
        document_id: &str,
        name: &str,
    ) -> anyhow::Result<crate::Extraction> {
        let bytes = {
            let storage = self.storage.read().await;
            let len = storage
                .blob_len(document_id)
                .await?
                .ok_or_else(|| anyhow::anyhow!("original {document_id} is unavailable"))?;
            anyhow::ensure!(
                len <= MAX_ORIGINAL_BYTES,
                "original is {len} bytes, exceeding the {MAX_ORIGINAL_BYTES}-byte limit"
            );
            storage
                .blob(document_id)
                .await?
                .ok_or_else(|| anyhow::anyhow!("original {document_id} is unavailable"))?
        };
        tokio::select! {
            biased;
            _ = self.cancel.cancelled() => anyhow::bail!("extraction cancelled at shutdown"),
            result = extract(bytes, name) => Ok(result?),
        }
    }

    /// Explicitly create another extraction without changing the shared default.
    pub async fn create_extraction(
        &self,
        namespace_id: NamespaceId,
        document_id: &str,
    ) -> anyhow::Result<()> {
        let _local = self.local_operation.lock().await;
        anyhow::ensure!(!self.cancel.is_cancelled(), "the pipeline is shutting down");
        let name = {
            let storage = self.storage.read().await;
            let head = storage
                .document_head(namespace_id, document_id)
                .await?
                .ok_or_else(|| {
                    anyhow::anyhow!("document {document_id} is not in this collection")
                })?;
            anyhow::ensure!(
                head.is_active(),
                "document {document_id} is not an active member"
            );
            head.record.expect("active membership has a record").name
        };
        let collection = namespace_id.to_string();
        self.progress.enqueue(&collection, Stage::Extract).await;
        self.progress.start(&collection, Stage::Extract).await;
        let result = async {
            let extraction = self.extract_original(document_id, &name).await?;
            self.storage
                .read()
                .await
                .publish_extraction(namespace_id, document_id, extraction)
                .await?;
            Ok::<_, anyhow::Error>(())
        }
        .await;
        if result.is_ok() {
            self.progress.finish_ok(&collection, Stage::Extract).await;
        } else {
            self.progress.finish_err(&collection, Stage::Extract).await;
        }
        result
    }

    /// Change the shared default and reconcile this source's disposable index.
    pub async fn select_extraction(
        &self,
        namespace_id: NamespaceId,
        document_id: &str,
        extraction: &str,
    ) -> anyhow::Result<()> {
        self.storage
            .read()
            .await
            .select_extraction(namespace_id, document_id, extraction)
            .await?;
        self.index_queue
            .enqueue(namespace_id, document_id.to_string())
            .await;
        Ok(())
    }

    /// Reconcile local index records and request the ordinary catalog acquisition.
    /// No startup operation invokes a parser.
    pub async fn resume_collection(
        &self,
        namespace_id: NamespaceId,
        index: &milli::Index,
    ) -> anyhow::Result<()> {
        let heads = self
            .storage
            .read()
            .await
            .document_heads(namespace_id)
            .await?;
        let mut ids: std::collections::HashSet<_> = heads.into_iter().map(|head| head.id).collect();
        ids.extend(
            crate::search::indexed_identities(index, &namespace_id.to_string())?.into_keys(),
        );
        for id in ids {
            self.index_queue.enqueue(namespace_id, id).await;
        }
        if let Some(watcher) = self.watchers.read().await.get(&namespace_id) {
            watcher.acquire_catalog();
        }
        Ok(())
    }

    /// Hide a retained source and reconcile search.
    pub async fn trash_document(
        &self,
        namespace_id: NamespaceId,
        document_id: &str,
    ) -> anyhow::Result<()> {
        self.storage
            .read()
            .await
            .trash_document(namespace_id, document_id)
            .await?;
        self.index_queue
            .enqueue(namespace_id, document_id.to_string())
            .await;
        Ok(())
    }

    /// Restore a source without invoking a parser.
    pub async fn restore_document(
        &self,
        namespace_id: NamespaceId,
        document_id: &str,
    ) -> anyhow::Result<()> {
        self.storage
            .read()
            .await
            .restore_document(namespace_id, document_id)
            .await?;
        self.index_queue
            .enqueue(namespace_id, document_id.to_string())
            .await;
        Ok(())
    }

    /// Current collection progress.
    pub async fn get_progress(&self, collection_id: &str) -> Option<PipelineProgress> {
        self.progress.get(collection_id).await
    }

    /// Progress for collections with active work.
    pub async fn get_all_progress(&self) -> Vec<PipelineProgress> {
        self.progress.get_all_active().await
    }

    /// The current backend operation counters.
    pub fn progress_tracker(&self) -> &ProgressTracker {
        &self.progress
    }

    /// Request cancellation.
    pub fn shutdown(&self) {
        self.cancel.cancel();
    }

    /// Cancel operations and join everything that can access storage.
    pub async fn shutdown_and_join(&self) -> anyhow::Result<()> {
        let mut done = self.shutdown.lock().await;
        if *done {
            return Ok(());
        }
        self.cancel.cancel();
        let _local = self.local_operation.lock().await;
        let watchers = std::mem::take(&mut *self.watchers.write().await);
        for (_, watcher) in watchers {
            watcher.shutdown().await?;
        }
        let tasks = std::mem::take(&mut *self.tasks.lock().expect("pipeline task lock poisoned"));
        for task in tasks {
            task.await?;
        }
        self.progress.shutdown().await?;
        *done = true;
        Ok(())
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
