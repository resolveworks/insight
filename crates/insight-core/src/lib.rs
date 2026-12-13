//! Insight Core - business logic for local-first document research.
//!
//! - [`storage`]: collections, documents, results and blobs over iroh; the
//!   original file is the document and Xberg's plain text is the citable text
//! - [`extraction`]: the one extraction profile, from stored bytes and basename
//!   to app-owned evidence
//! - [`pipeline`]: import, serial extraction and index reconciliation
//! - [`search`]: the disposable local milli index
//! - [`research`]: the scoped list/search/read/find/figure operations shared by
//!   the chat tools and the desktop reader
//! - [`tools`], [`runtime`], [`memory`]: the rig agent, its scoped tools and
//!   its local conversation transcripts
//! - [`providers`]: remote inference provider configuration

pub mod chat;
pub mod config;
pub mod extraction;
pub mod memory;
pub mod ocr;
pub mod pipeline;
pub mod providers;
pub mod research;
pub mod runtime;
pub mod search;
pub mod storage;
pub mod tools;

use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::Context;
use tokio::sync::{watch, MutexGuard, RwLock};
use tokio_util::sync::CancellationToken;

use milli::update::IndexerConfig;
use milli::Index;
use serde::{Deserialize, Serialize};

/// Collection info - the canonical summary used across API responses and agent
/// context.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CollectionInfo {
    /// The collection's namespace id.
    pub id: String,
    /// `None` until the collection's metadata has synced from a peer.
    pub name: Option<String>,
    /// Visible members: active documents, plus known entries whose membership
    /// record has not arrived yet.
    ///
    /// [`search::catalog_counts`] reads these without touching evidence.
    #[serde(default)]
    pub document_count: usize,
    /// When the collection was created (ISO 8601).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
}

pub use chat::{from_messages, ChatEvent, RunTranscript, TranscriptItem, TranscriptKind};
pub use config::{Config, Settings, SettingsError, SettingsFile};
pub use extraction::{Diagnostics, Extraction, Method};
pub use memory::{ConversationSummary, FileConversationMemory, DEFAULT_TITLE};
pub use pipeline::{AppEvent, ImportReport, Pipeline, PipelineProgress};
pub use providers::{ModelChoice, ProviderSettings};
pub use research::{
    Citation, DocumentExtraction, DocumentPage, DocumentStatus, DocumentSummary, ExtractionRange,
    FigureHandle, MembershipView, Passage, Research, ResearchError, SearchHit, SearchResponse,
    TextSegment,
};
pub use runtime::{send_message, BASE_SYSTEM_PROMPT};
pub use search::{spawn_index_worker, IndexWorkerHandle};
pub use storage::Storage;

/// One active chat run, as the lifecycle registry needs it.
struct ActiveChatRun {
    /// Identifies this run so cleanup never removes a newer run's entry.
    id: u64,
    cancel: CancellationToken,
    /// Set when the run's task has finished, including on panic.
    done: watch::Receiver<bool>,
}

#[derive(Default)]
struct ChatRunsState {
    /// Whether shutdown has stopped new runs from being admitted.
    admitting: bool,
    next_id: u64,
    active: HashMap<String, ActiveChatRun>,
}

/// The lifecycle of the conversation runs a chat command starts.
///
/// A run is registered before its task is spawned, so shutdown cannot miss one
/// between admission and execution. Shutdown stops admission first, then
/// cancels and joins every registered run; a later start fails instead of
/// racing the stores closed. A completed run removes only its own entry, so
/// cleanup can never drop a newer registration under the same conversation.
#[derive(Clone)]
struct ChatRuns {
    inner: Arc<Mutex<ChatRunsState>>,
}

impl Default for ChatRuns {
    fn default() -> Self {
        Self {
            inner: Arc::new(Mutex::new(ChatRunsState {
                admitting: true,
                next_id: 0,
                active: HashMap::new(),
            })),
        }
    }
}

/// A registered chat run's completion.
///
/// Awaiting it returns after the run's task has finished. Any number of callers
/// may wait; none of them observes completion early.
pub struct ChatRunCompletion {
    done: watch::Receiver<bool>,
}

impl ChatRunCompletion {
    /// Wait until the run's task has finished.
    pub async fn wait(mut self) {
        let _ = self.done.wait_for(|done| *done).await;
    }
}

impl ChatRuns {
    /// Register and spawn a run for `conversation_id`.
    ///
    /// Fails when the app is shutting down, or when the conversation already
    /// has an active run: two runs for one conversation would race the
    /// transcript, and replacing the registration would leave the first run
    /// untracked.
    fn start<F, Fut>(&self, conversation_id: String, run: F) -> anyhow::Result<()>
    where
        F: FnOnce(CancellationToken) -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let handle =
            tokio::runtime::Handle::try_current().context("a chat run requires a tokio runtime")?;
        let cancel = CancellationToken::new();
        let (done, done_rx) = watch::channel(false);
        let run_id = {
            let mut runs = self.inner.lock().expect("chat run registry lock poisoned");
            anyhow::ensure!(
                runs.admitting,
                "the app is shutting down and accepts no new chat runs"
            );
            anyhow::ensure!(
                !runs.active.contains_key(&conversation_id),
                "conversation {conversation_id} already has an active chat run"
            );
            runs.next_id += 1;
            let id = runs.next_id;
            runs.active.insert(
                conversation_id.clone(),
                ActiveChatRun {
                    id,
                    cancel: cancel.clone(),
                    done: done_rx,
                },
            );
            id
        };

        let registry = self.clone();
        handle.spawn(async move {
            let _completion = ChatRunGuard {
                registry,
                conversation_id,
                run_id,
                done,
            };
            run(cancel).await;
        });
        Ok(())
    }

    /// Cancel `conversation_id`'s active run and return its completion.
    ///
    /// `None` means the conversation has no active run. The completion is
    /// returned even when the run had already been cancelled, so a caller that
    /// is deleting the conversation waits for the same task everyone else
    /// does.
    fn cancel(&self, conversation_id: &str) -> Option<ChatRunCompletion> {
        let runs = self.inner.lock().expect("chat run registry lock poisoned");
        runs.active.get(conversation_id).map(|run| {
            run.cancel.cancel();
            ChatRunCompletion {
                done: run.done.clone(),
            }
        })
    }

    /// Stop admitting runs, cancel every active run and return their
    /// completions.
    fn stop_admission(&self) -> Vec<ChatRunCompletion> {
        let mut runs = self.inner.lock().expect("chat run registry lock poisoned");
        runs.admitting = false;
        runs.active
            .values()
            .map(|run| {
                run.cancel.cancel();
                ChatRunCompletion {
                    done: run.done.clone(),
                }
            })
            .collect()
    }
}

/// Remove a finished run's own registration, then signal every waiter.
struct ChatRunGuard {
    registry: ChatRuns,
    conversation_id: String,
    run_id: u64,
    done: watch::Sender<bool>,
}

impl Drop for ChatRunGuard {
    fn drop(&mut self) {
        {
            let mut runs = self
                .registry
                .inner
                .lock()
                .expect("chat run registry lock poisoned");
            let is_this_run = runs
                .active
                .get(&self.conversation_id)
                .is_some_and(|run| run.id == self.run_id);
            if is_this_run {
                runs.active.remove(&self.conversation_id);
            }
        }
        let _ = self.done.send(true);
    }
}

/// Why a shutdown was never completed, so a later caller knows whether it has
/// to do the work.
struct ShutdownState {
    completed: bool,
}

/// Serializes collection lifetimes with global index rebuilds, not document operations.
#[derive(Default)]
struct CollectionAdmin {
    serial: tokio::sync::Mutex<()>,
    stopping: AtomicBool,
}

impl CollectionAdmin {
    async fn enter(&self) -> anyhow::Result<MutexGuard<'_, ()>> {
        self.ensure_open()?;
        let guard = self.serial.lock().await;
        self.ensure_open()?;
        Ok(guard)
    }

    fn ensure_open(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            !self.stopping.load(Ordering::Acquire),
            "the app is shutting down and accepts no collection administration"
        );
        Ok(())
    }

    fn stop_admission(&self) {
        self.stopping.store(true, Ordering::Release);
    }

    async fn drain(&self) {
        drop(self.serial.lock().await);
    }
}

/// Application state shared across Tauri commands.
#[derive(Clone)]
pub struct AppState {
    /// Paths and settings file location.
    pub config: Config,
    /// Shared device-local preferences.
    pub settings: Arc<SettingsFile>,
    /// Storage - initialized in setup(), always available to commands.
    pub storage: Arc<RwLock<Storage>>,
    /// Search index - shared for reads, writes go through the index worker.
    ///
    /// Note: no `RwLock` needed since LMDB handles read concurrency internally.
    pub search: Arc<Index>,
    /// Index worker handle for search write operations.
    pub index_worker: IndexWorkerHandle,
    /// File-backed conversation memory (messages + metadata sidecars).
    pub memory: Arc<FileConversationMemory>,
    /// Import, extraction and indexing pipeline.
    pub pipeline: Arc<Pipeline>,
    /// The conversation runs this state admits, cancels and joins.
    chat_runs: ChatRuns,
    collection_admin: Arc<CollectionAdmin>,
    /// Serializes shutdown so every concurrent caller returns only after the
    /// one performing it has finished.
    shutdown: Arc<tokio::sync::Mutex<ShutdownState>>,
}

impl AppState {
    /// Create `AppState` with initialized storage and search.
    ///
    /// Called from setup() where Tauri's async runtime is available.
    ///
    /// Returns the state and a receiver for application-layer events
    /// (pipeline progress, collection invalidation and sharing status) that
    /// should be forwarded to the frontend.
    pub async fn new(
        config: Config,
    ) -> anyhow::Result<(Self, tokio::sync::mpsc::UnboundedReceiver<AppEvent>)> {
        let storage = Storage::open(&config.iroh_dir).await?;

        let index = search::open_index(&config.search_dir)?;
        let indexer_config = IndexerConfig::default();

        let storage = Arc::new(RwLock::new(storage));
        let search = Arc::new(index);

        let index_worker = spawn_index_worker(search.clone(), indexer_config);

        let memory = Arc::new(FileConversationMemory::new(
            config.conversations_dir.clone(),
        )?);

        let settings = Arc::new(SettingsFile::new(config.settings_file.clone()));
        let (pipeline, events_rx) =
            Pipeline::new(storage.clone(), index_worker.clone(), settings.clone());

        Ok((
            Self {
                config,
                settings,
                storage,
                search,
                index_worker,
                memory,
                pipeline: Arc::new(pipeline),
                chat_runs: ChatRuns::default(),
                collection_admin: Arc::new(CollectionAdmin::default()),
                shutdown: Arc::new(tokio::sync::Mutex::new(ShutdownState { completed: false })),
            },
            events_rx,
        ))
    }

    /// The scoped research operations over this state's index and storage.
    pub fn research(&self) -> Research {
        Research::new(self.search.clone(), self.storage.clone())
    }

    /// Register and start a chat run for one conversation.
    ///
    /// The run is owned by this state from the moment this returns: shutdown
    /// stops admitting new runs, cancels this one and waits for it to finish
    /// before any store closes. Starting a second run for the same conversation
    /// while one is active is an error, and a start after shutdown has begun is
    /// an error; neither replaces or loses a registration.
    pub fn start_chat_run<F, Fut>(&self, conversation_id: &str, run: F) -> anyhow::Result<()>
    where
        F: FnOnce(CancellationToken) -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        self.chat_runs.start(conversation_id.to_string(), run)
    }

    /// Cancel a conversation's active chat run.
    ///
    /// Returns its completion so a caller that is about to delete the
    /// conversation can wait for the run to stop writing its transcript. `None`
    /// means no run is active.
    pub fn cancel_chat_run(&self, conversation_id: &str) -> Option<ChatRunCompletion> {
        self.chat_runs.cancel(conversation_id)
    }

    /// Stop the app: every background task, then the endpoint and the stores.
    ///
    /// This is the app's shutdown contract, and the counterpart of
    /// [`AppState::new`]. It
    ///
    /// 1. stops admitting collection administration and chat runs, cancels
    ///    active chat runs, then waits for both to finish before tearing down
    ///    the pipeline and stores,
    /// 2. settles in-flight publications, stops collection watchers and
    ///    acquisition, then drains all accepted indexing work,
    /// 3. stops the search index writer and waits for its thread, releasing the
    ///    index directory,
    /// 4. shuts storage down: the docs engine, gossip, the blob store and the
    ///    endpoint, in that order, which flushes the stores to disk and releases
    ///    the files they hold.
    ///
    /// Concurrent callers are serialized: each returns only after the one
    /// performing the shutdown has completed, never as soon as another caller
    /// has taken the tasks. Afterwards the app's data directory can be opened
    /// again in this process, which is what makes a restart observable without
    /// a process boundary. The state must not be used after this returns, and
    /// calling it again after a successful shutdown is a no-op.
    pub async fn shutdown(&self) -> anyhow::Result<()> {
        let mut shutdown = self.shutdown.lock().await;
        if shutdown.completed {
            return Ok(());
        }

        tracing::info!("Shutting the app down");

        self.collection_admin.stop_admission();
        self.pipeline.stop_local_operations();
        // An admitted collection removal can be waiting for a chat run to finish too.
        let runs = self.chat_runs.stop_admission();
        for run in runs {
            run.wait().await;
        }
        // Admission remains closed after this barrier; no admin lock needs to
        // be held while the pipeline is cancelled and drained.
        self.collection_admin.drain().await;

        // Each stage joins its tasks even on error. Keep this order and let
        // the stores flush before returning the first teardown failure.
        let pipeline = self.pipeline.shutdown_and_join().await;
        let writer = self.index_worker.shutdown().await;
        let storage = self.storage.read().await.shutdown().await;
        pipeline.and(writer).and(storage)?;

        shutdown.completed = true;
        tracing::info!("App shut down");
        Ok(())
    }

    /// Restore provider configuration from settings and resume existing
    /// collections. Called once at startup.
    ///
    /// Subscribe to every existing collection before resuming live sync.
    /// Watchers acquire missing peer content without repairing the local index.
    ///
    /// Fails when the persisted settings cannot be read or parsed; invalid
    /// settings are never silently treated as an unconfigured provider.
    pub async fn restore_configs_from_settings(&self) -> anyhow::Result<()> {
        {
            let _admin = self.collection_admin.enter().await?;
            self.watch_existing_collections().await;
        }

        let settings = self.settings.load().context("failed to load settings")?;
        if let Some(ref provider) = settings.provider {
            match providers::build_model(provider) {
                Ok(_) => tracing::info!(
                    family = %provider.family,
                    model = %provider.model,
                    "Chat provider configured"
                ),
                Err(e) => tracing::warn!(
                    family = %provider.family,
                    error = %e,
                    "Configured chat provider failed validation; chat will be unavailable until it is reconfigured"
                ),
            }
        }

        Ok(())
    }

    /// Subscribe to and resume live sync for every existing collection.
    async fn watch_existing_collections(&self) {
        let collections = {
            let storage = self.storage.read().await;
            match storage.list_collections().await {
                Ok(c) => c,
                Err(e) => {
                    tracing::warn!("Failed to list collections for watching: {}", e);
                    return;
                }
            }
        };

        for (namespace_id, _) in &collections {
            // Subscribe before sync starts so startup neighbor and sync events
            // reach the watcher rather than landing before it listens.
            if let Err(e) = self.pipeline.watch(*namespace_id).await {
                tracing::error!(
                    namespace = %namespace_id,
                    error = %e,
                    "Failed to watch collection at startup"
                );
                continue;
            }

            if let Err(e) = self.storage.read().await.resume_sync(*namespace_id).await {
                tracing::warn!(
                    namespace = %namespace_id,
                    error = %e,
                    "Failed to resume collection sync at startup"
                );
            }
        }

        tracing::info!(
            "Started watching {} existing collections",
            collections.len()
        );
    }

    /// Start watching a namespace for pipeline events.
    pub async fn watch_namespace(
        &self,
        namespace_id: iroh_docs::NamespaceId,
    ) -> anyhow::Result<()> {
        let _admin = self.collection_admin.enter().await?;
        self.pipeline.watch(namespace_id).await
    }

    /// Join a collection from an invitation.
    ///
    /// Registers the collection locally and starts syncing it. The namespace
    /// exists from this point on; its metadata and documents arrive as peers
    /// become reachable, so rejoining with the same invitation is idempotent.
    ///
    /// The watcher is attached before sync starts so the initial neighbor and
    /// sync events are observed.
    pub async fn join_collection(
        &self,
        invitation: &str,
    ) -> anyhow::Result<iroh_docs::NamespaceId> {
        let ticket: iroh_docs::DocTicket = invitation.parse().context("Invalid invitation")?;
        let namespace_id = ticket.capability.id();
        let _admin = self.collection_admin.enter().await?;

        {
            let storage = self.storage.read().await;
            storage.register_collection(&ticket).await?;
        }

        self.pipeline.watch(namespace_id).await?;

        {
            let storage = self.storage.read().await;
            storage.start_collection_sync(&ticket).await?;
        }

        // An existing watcher may already have scanned before this rejoin.
        self.pipeline.acquire_catalog(namespace_id).await;

        tracing::info!("Joined collection {}", namespace_id);

        Ok(namespace_id)
    }

    /// Rebuild the disposable search index for all local collections from
    /// their published extractions, without downloading or extracting anything.
    /// Searches may see incomplete results until the rebuild succeeds.
    pub async fn rebuild_search_index(&self) -> anyhow::Result<()> {
        let _admin = self.collection_admin.enter().await?;
        self.pipeline.rebuild_search_index().await
    }

    /// Remove a collection and delete its conversations and search index entries.
    ///
    /// Cancels in-flight conversations and drains the collection's pipeline
    /// before removing the namespace. A rejoin cannot race that removal.
    pub async fn remove_collection(
        &self,
        namespace_id: iroh_docs::NamespaceId,
    ) -> anyhow::Result<()> {
        let _admin = self.collection_admin.enter().await?;
        let collection_id = namespace_id.to_string();
        tracing::info!("Removing collection {}", collection_id);

        let summaries = self.memory.list_summaries(&collection_id).await?;
        for summary in summaries {
            if let Some(run) = self.chat_runs.cancel(&summary.id) {
                // A run can still be writing this conversation's transcript;
                // deleting it underneath the run would let the commit recreate
                // it after the collection is gone.
                run.wait().await;
            }
        }

        self.pipeline.unwatch(&namespace_id).await?;

        {
            let storage = self.storage.read().await;
            storage.remove_collection(namespace_id).await?;
        }

        // The namespace is gone. Always delete its private conversations, even
        // if the disposable index is unavailable.
        let (index, memory) = tokio::join!(
            self.index_worker
                .delete_collection_documents(collection_id.clone()),
            self.memory.delete_collection_conversations(&collection_id),
        );
        match index {
            Ok(deleted_count) => {
                tracing::info!(deleted_count, collection = %collection_id, "Deleted search records");
            }
            Err(error) => {
                tracing::error!(%error, collection = %collection_id, "Failed to delete disposable search records");
            }
        }
        memory?;

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// An AppState over a temporary data directory.
    async fn test_state() -> (tempfile::TempDir, AppState) {
        let temp_dir = tempfile::tempdir().unwrap();
        let config = Config {
            data_dir: temp_dir.path().to_path_buf(),
            iroh_dir: temp_dir.path().join("iroh"),
            search_dir: temp_dir.path().join("search"),
            conversations_dir: temp_dir.path().join("conversations"),
            settings_file: temp_dir.path().join("settings.json"),
        };
        std::fs::create_dir_all(&config.iroh_dir).unwrap();
        std::fs::create_dir_all(&config.search_dir).unwrap();
        let (state, _events) = AppState::new(config).await.unwrap();
        (temp_dir, state)
    }

    async fn share(state: &AppState, collection: iroh_docs::NamespaceId) -> String {
        state
            .storage
            .read()
            .await
            .share_collection(collection)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn shutdown_rejects_collection_admin_before_the_stores_close() {
        let (_dir, state) = test_state().await;
        let (namespace, _) = state
            .storage
            .read()
            .await
            .create_collection("Still open during shutdown")
            .await
            .unwrap();
        let (cancelled, cancelling) = tokio::sync::oneshot::channel();
        let (release, released) = tokio::sync::oneshot::channel();
        state
            .start_chat_run("hold-shutdown", |cancel| async move {
                cancel.cancelled().await;
                cancelled.send(()).unwrap();
                released.await.unwrap();
            })
            .unwrap();

        let shutting_down = state.clone();
        let shutdown = tokio::spawn(async move { shutting_down.shutdown().await });
        cancelling.await.unwrap();
        let error =
            tokio::time::timeout(Duration::from_secs(5), state.remove_collection(namespace))
                .await
                .expect("new admin calls must not wait for shutdown")
                .unwrap_err();
        assert!(error.to_string().contains("shutting down"), "{error}");
        let error = tokio::time::timeout(Duration::from_secs(5), state.rebuild_search_index())
            .await
            .expect("a new rebuild must not wait for shutdown")
            .unwrap_err();
        assert!(error.to_string().contains("shutting down"), "{error}");
        assert!(state
            .storage
            .read()
            .await
            .collection_exists(namespace)
            .await
            .unwrap());

        release.send(()).unwrap();
        shutdown.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn rebuild_reports_when_the_index_cannot_be_cleared() {
        let (_dir, state) = test_state().await;
        state.index_worker.shutdown().await.unwrap();
        let error = state.rebuild_search_index().await.unwrap_err();
        assert!(
            error.to_string().contains("failed to clear search index"),
            "{error:#}"
        );
        state.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn removing_a_collection_deletes_conversations_even_if_search_is_unavailable() {
        let (_dir, state) = test_state().await;
        let (namespace, _) = state
            .storage
            .read()
            .await
            .create_collection("Remove private history")
            .await
            .unwrap();
        let collection = namespace.to_string();
        state
            .memory
            .create(&collection, "chat", BASE_SYSTEM_PROMPT)
            .await
            .unwrap();
        state.index_worker.shutdown().await.unwrap();

        state.remove_collection(namespace).await.unwrap();

        assert!(state
            .memory
            .list_summaries(&collection)
            .await
            .unwrap()
            .is_empty());
        assert!(!state
            .storage
            .read()
            .await
            .collection_exists(namespace)
            .await
            .unwrap());
        state.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn join_rejects_an_invalid_invitation() {
        let (_dir, state) = test_state().await;
        let error = state
            .join_collection("not an invitation")
            .await
            .unwrap_err();
        assert_eq!(error.to_string(), "Invalid invitation");
        state.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn join_with_an_unreachable_peer_is_listed_pending() {
        let (_source_dir, source) = test_state().await;
        let (collection, _) = source
            .storage
            .write()
            .await
            .create_collection("Gone before join")
            .await
            .unwrap();
        let invitation = share(&source, collection).await;

        source
            .storage
            .read()
            .await
            .remove_collection(collection)
            .await
            .unwrap();

        let (_target_dir, target) = test_state().await;
        let joined = target.join_collection(&invitation).await.unwrap();
        assert_eq!(joined, collection);

        let storage = target.storage.read().await;
        assert!(storage.collection_exists(collection).await.unwrap());
        let collections = storage.list_collections().await.unwrap();
        assert_eq!(collections.len(), 1);
        assert_eq!(collections[0].0, collection);
        assert!(collections[0].1.is_none());

        source.shutdown().await.unwrap();
        target.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn rejoin_is_idempotent() {
        let (_source_dir, source) = test_state().await;
        let (collection, _) = source
            .storage
            .write()
            .await
            .create_collection("Pending")
            .await
            .unwrap();
        let invitation = share(&source, collection).await;
        source
            .storage
            .read()
            .await
            .remove_collection(collection)
            .await
            .unwrap();

        let (_target_dir, target) = test_state().await;
        assert_eq!(
            target.join_collection(&invitation).await.unwrap(),
            collection
        );
        assert_eq!(
            target.join_collection(&invitation).await.unwrap(),
            collection
        );

        let storage = target.storage.read().await;
        assert!(storage.collection_exists(collection).await.unwrap());
        assert_eq!(storage.list_collections().await.unwrap().len(), 1);

        source.shutdown().await.unwrap();
        target.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn startup_watches_and_resumes_pending_collections() {
        let (_source_dir, source) = test_state().await;
        let (collection, _) = source
            .storage
            .write()
            .await
            .create_collection("Pending at startup")
            .await
            .unwrap();
        let invitation = share(&source, collection).await;

        let (_target_dir, target) = test_state().await;
        let ticket: iroh_docs::DocTicket = invitation.parse().unwrap();
        target
            .storage
            .read()
            .await
            .register_collection(&ticket)
            .await
            .unwrap();

        let storage = target.storage.read().await;
        assert!(storage.list_collections().await.unwrap()[0].1.is_none());
        assert!(
            !storage
                .collection_sharing_status(collection)
                .await
                .unwrap()
                .sync_running
        );
        drop(storage);

        target.restore_configs_from_settings().await.unwrap();

        assert!(
            target
                .storage
                .read()
                .await
                .collection_sharing_status(collection)
                .await
                .unwrap()
                .sync_running
        );

        source.shutdown().await.unwrap();
        target.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn remove_then_rejoin_attaches_a_fresh_watcher() {
        let (_source_dir, source) = test_state().await;
        let (_target_dir, target) = test_state().await;
        let (collection, _) = source
            .storage
            .write()
            .await
            .create_collection("Rejoined")
            .await
            .unwrap();
        let invitation = share(&source, collection).await;

        assert_eq!(
            target.join_collection(&invitation).await.unwrap(),
            collection
        );

        target.remove_collection(collection).await.unwrap();
        assert!(!target
            .storage
            .read()
            .await
            .collection_exists(collection)
            .await
            .unwrap());

        assert_eq!(
            target.join_collection(&invitation).await.unwrap(),
            collection
        );

        let path = _source_dir.path().join("after-removal.txt");
        std::fs::write(&path, b"written after rejoining").unwrap();
        let imported = source.pipeline.import_files(collection, vec![path]).await;
        assert!(imported.failed.is_empty(), "{:?}", imported.failed);

        tokio::time::timeout(Duration::from_secs(120), async {
            loop {
                let heads = target
                    .storage
                    .read()
                    .await
                    .document_heads(collection)
                    .await
                    .unwrap();
                if let Some(head) = heads.first() {
                    if let Some(record) = &head.record {
                        if record.name == "after-removal.txt" {
                            break;
                        }
                    }
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .expect("the rejoined collection should receive the new document");

        source.shutdown().await.unwrap();
        target.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn pending_collection_can_be_removed_and_rejoined() {
        let (_source_dir, source) = test_state().await;
        let (collection, _) = source
            .storage
            .write()
            .await
            .create_collection("Gone before join")
            .await
            .unwrap();
        let invitation = share(&source, collection).await;
        source
            .storage
            .read()
            .await
            .remove_collection(collection)
            .await
            .unwrap();

        let (_target_dir, target) = test_state().await;
        assert_eq!(
            target.join_collection(&invitation).await.unwrap(),
            collection
        );
        target.remove_collection(collection).await.unwrap();
        assert!(!target
            .storage
            .read()
            .await
            .collection_exists(collection)
            .await
            .unwrap());

        assert_eq!(
            target.join_collection(&invitation).await.unwrap(),
            collection
        );
        let storage = target.storage.read().await;
        let collections = storage.list_collections().await.unwrap();
        assert_eq!(collections.len(), 1);
        assert_eq!(collections[0].0, collection);
        assert!(collections[0].1.is_none());

        source.shutdown().await.unwrap();
        target.shutdown().await.unwrap();
    }
}
