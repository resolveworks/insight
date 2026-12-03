//! Collection progress for local imports and background pipeline work.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, watch, Mutex};
use tokio::task::JoinHandle;
use tokio::time::{self, Instant};
use tokio_util::sync::CancellationToken;

use super::types::Stage;
use super::{AppEvent, FailedFile, ImportFailureKind};

const PROGRESS_FLUSH_INTERVAL: Duration = Duration::from_millis(50);

/// The current progress of a collection's pipeline.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PipelineProgress {
    /// Collection namespace.
    pub collection_id: String,
    /// The order of this snapshot relative to other progress snapshots.
    pub revision: u64,
    /// Whether import or background pipeline work is outstanding.
    pub active: bool,
    /// The current or latest completed period of import activity.
    pub import: Option<ImportProgress>,
}

impl PipelineProgress {
    /// Whether the collection's pipeline still has work to do.
    pub fn is_active(&self) -> bool {
        self.active
    }
}

/// Aggregate progress for a period of overlapping import requests.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportProgress {
    /// Identity of this period, including its terminal snapshot.
    pub id: u64,
    /// Number of submitted paths in this period.
    pub total: usize,
    /// Number of paths with an outcome, including duplicates and failures.
    pub done: usize,
    /// Whether any import requests still have outstanding paths.
    pub active: bool,
    /// Whether at least one new search result was made available.
    pub searchable: bool,
    /// Number of files that could not be imported.
    pub failed_to_import: usize,
    /// Number of imported files that could not be indexed.
    pub failed_to_index: usize,
    /// Page counts reported by one in-progress extraction, if available.
    pub reading: Option<ReadingProgress>,
}

/// Reported page progress for one file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadingProgress {
    /// Display name of the file.
    pub name: String,
    /// Distinct pages read, as reported by the extractor.
    pub pages_read: usize,
}

#[derive(Default)]
struct StageProgress {
    pending: usize,
    running: usize,
}

struct Reader {
    name: String,
    pages_read: Arc<AtomicUsize>,
    // Only the Reading guard owns this token. The page sink cannot keep a
    // finished extraction eligible by retaining or updating its counter.
    live: Weak<()>,
}

#[derive(Default)]
struct CollectionProgress {
    snapshot: PipelineProgress,
    last_emitted_revision: u64,
    stages: [StageProgress; 2],
    outstanding: HashMap<u64, usize>,
    failures: Vec<FailedFile>,
    readers: Vec<Reader>,
}

impl CollectionProgress {
    fn stage_mut(&mut self, stage: Stage) -> &mut StageProgress {
        &mut self.stages[match stage {
            Stage::Extract => 0,
            Stage::Index => 1,
        }]
    }

    fn refresh_active(&mut self) -> bool {
        let active = !self.outstanding.is_empty()
            || self.stages.iter().any(|s| s.pending > 0 || s.running > 0);
        let changed = self.snapshot.active != active;
        self.snapshot.active = active;
        changed
    }

    fn prune_readers(&mut self) {
        self.readers.retain(|reader| reader.live.strong_count() > 0);
    }

    fn sample_reading(&mut self) -> bool {
        self.prune_readers();
        let Some(import) = &mut self.snapshot.import else {
            return false;
        };
        // Promote the first reportable reader, then stick to it while it is
        // alive. Readers without a reported page count don't take the slot.
        let reported = self.readers.iter().enumerate().find_map(|(i, reader)| {
            let pages = reader.pages_read.load(Ordering::Relaxed);
            (pages > 0 && reader.live.strong_count() > 0).then_some((i, pages))
        });
        let current = reported.map(|(i, pages)| {
            self.readers.swap(0, i);
            (self.readers[0].name.as_str(), pages)
        });
        if current
            == import
                .reading
                .as_ref()
                .map(|r| (r.name.as_str(), r.pages_read))
        {
            return false;
        }
        import.reading = current.map(|(name, pages_read)| ReadingProgress {
            name: name.to_owned(),
            pages_read,
        });
        true
    }

    fn emit(&mut self, events: &mpsc::UnboundedSender<AppEvent>) {
        let _ = events.send(AppEvent::Progress(self.snapshot.clone()));
        self.last_emitted_revision = self.snapshot.revision;
    }
}

struct State {
    collections: HashMap<String, CollectionProgress>,
    // One entry per collection with deferred changes or live page counters.
    pending: HashSet<String>,
    next_request: u64,
    // Collection removal or a new import period must not reset revisions.
    revision: u64,
    events: mpsc::UnboundedSender<AppEvent>,
}

impl State {
    fn collection_or_insert(&mut self, id: &str) -> &mut CollectionProgress {
        if !self.collections.contains_key(id) {
            self.collections.insert(
                id.to_owned(),
                CollectionProgress {
                    snapshot: PipelineProgress {
                        collection_id: id.to_owned(),
                        ..PipelineProgress::default()
                    },
                    ..CollectionProgress::default()
                },
            );
        }
        self.collection_mut(id)
    }

    fn collection_mut(&mut self, id: &str) -> &mut CollectionProgress {
        self.collections
            .get_mut(id)
            .unwrap_or_else(|| panic!("pipeline invariant violated: untracked collection {id}"))
    }

    fn flush(&mut self) -> bool {
        self.pending.retain(|id| {
            let collection = self.collections.get_mut(id).expect("scheduled collection");
            if collection.sample_reading()
                || collection.snapshot.revision != collection.last_emitted_revision
            {
                // Order deferred events after any milestones already emitted.
                self.revision += 1;
                collection.snapshot.revision = self.revision;
                collection.emit(&self.events);
            }
            !collection.readers.is_empty()
        });
        !self.pending.is_empty()
    }
}

/// Tracks file outcomes and pipeline activity across collections.
///
/// Stage jobs transition from `enqueue` to `start` to `finish_ok` or
/// `finish_err`. Stage counts never determine whether an import is complete.
#[derive(Clone)]
pub struct ProgressTracker {
    state: Arc<Mutex<State>>,
    wake: watch::Sender<()>,
    // Hold this lock across the join so concurrent shutdowns all wait for it.
    forwarder: Arc<Mutex<Option<JoinHandle<()>>>>,
}

impl ProgressTracker {
    /// Start tracking, forwarding snapshots until `cancel` is cancelled.
    pub fn new(events: mpsc::UnboundedSender<AppEvent>, cancel: CancellationToken) -> Self {
        let state = Arc::new(Mutex::new(State {
            collections: HashMap::new(),
            pending: HashSet::new(),
            next_request: 0,
            revision: 0,
            events,
        }));
        let (wake, updates) = watch::channel(());
        let forwarder = tokio::spawn(forward_progress(state.clone(), updates, cancel));
        Self {
            state,
            wake,
            forwarder: Arc::new(Mutex::new(Some(forwarder))),
        }
    }

    /// Wait for the progress forwarder after cancellation.
    pub async fn shutdown(&self) -> anyhow::Result<()> {
        let mut forwarder = self.forwarder.lock().await;
        if let Some(task) = forwarder.take() {
            task.await?;
        }
        Ok(())
    }

    /// Register a nonempty import request, joining any outstanding requests in this collection.
    pub async fn begin_import(&self, collection_id: &str, total: usize) -> ImportRequest {
        assert!(total > 0, "an import request must have at least one path");
        let mut state = self.state.lock().await;
        state.next_request += 1;
        let id = state.next_request;
        let collection = state.collection_or_insert(collection_id);
        let new_period = collection.outstanding.is_empty();
        if new_period {
            collection.snapshot.import = Some(ImportProgress {
                id,
                total: 0,
                done: 0,
                active: true,
                searchable: false,
                failed_to_import: 0,
                failed_to_index: 0,
                reading: None,
            });
            collection.failures = Vec::new();
        }
        collection
            .snapshot
            .import
            .as_mut()
            .expect("import progress")
            .total += total;
        collection.outstanding.insert(id, total);
        collection.refresh_active();
        self.changed(&mut state, collection_id, new_period);
        ImportRequest {
            tracker: self.clone(),
            collection_id: collection_id.to_owned(),
            id,
        }
    }

    /// Record that a stage job was queued.
    pub async fn enqueue(&self, collection_id: &str, stage: Stage) {
        let mut state = self.state.lock().await;
        let collection = state.collection_or_insert(collection_id);
        collection.stage_mut(stage).pending += 1;
        if collection.refresh_active() {
            self.changed(&mut state, collection_id, true);
        }
    }

    /// Record that a queued stage job started.
    pub async fn start(&self, collection_id: &str, stage: Stage) {
        let mut state = self.state.lock().await;
        let counts = state.collection_mut(collection_id).stage_mut(stage);
        assert!(
            counts.pending > 0,
            "pipeline invariant violated: {stage} job started with no pending job for collection {collection_id}"
        );
        counts.pending -= 1;
        counts.running += 1;
    }

    /// Record that a started stage job succeeded.
    pub async fn finish_ok(&self, collection_id: &str, stage: Stage) {
        self.finish(collection_id, stage).await;
    }

    /// Record that a started stage job failed.
    pub async fn finish_err(&self, collection_id: &str, stage: Stage) {
        self.finish(collection_id, stage).await;
    }

    async fn finish(&self, collection_id: &str, stage: Stage) {
        let mut state = self.state.lock().await;
        let collection = state.collection_mut(collection_id);
        let counts = collection.stage_mut(stage);
        assert!(
            counts.running > 0,
            "pipeline invariant violated: {stage} job finished with no active job for collection {collection_id}"
        );
        counts.running -= 1;
        if collection.refresh_active() {
            self.changed(&mut state, collection_id, true);
        }
    }

    fn changed(&self, state: &mut State, collection_id: &str, immediate: bool) {
        state.revision += 1;
        let collection = state
            .collections
            .get_mut(collection_id)
            .expect("changed collection");
        collection.snapshot.revision = state.revision;
        if immediate {
            collection.sample_reading();
            collection.emit(&state.events);
        } else {
            self.schedule(state, collection_id);
        }
    }

    fn schedule(&self, state: &mut State, collection_id: &str) {
        if state.pending.is_empty() {
            self.wake.send_replace(());
        }
        if !state.pending.contains(collection_id) {
            state.pending.insert(collection_id.to_owned());
        }
    }

    /// Get current collection progress, including the latest sampled reading detail.
    pub async fn get(&self, collection_id: &str) -> Option<PipelineProgress> {
        self.state
            .lock()
            .await
            .collections
            .get(collection_id)
            .map(|p| p.snapshot.clone())
    }

    /// Get collections with active work or retained import results.
    pub async fn get_all_active(&self) -> Vec<PipelineProgress> {
        self.state
            .lock()
            .await
            .collections
            .values()
            .map(|p| &p.snapshot)
            .filter(|p| p.active || p.import.is_some())
            .cloned()
            .collect()
    }

    /// Get failure details for the current or most recent import period, or none if stale.
    pub async fn import_failures(&self, collection_id: &str, import_id: u64) -> Vec<FailedFile> {
        self.state
            .lock()
            .await
            .collections
            .get(collection_id)
            .filter(|p| {
                p.snapshot
                    .import
                    .as_ref()
                    .is_some_and(|p| p.id == import_id)
            })
            .map(|p| p.failures.clone())
            .unwrap_or_default()
    }

    /// Forget a collection's progress after all import and stage work has drained.
    pub async fn forget_collection(&self, collection_id: &str) {
        let mut state = self.state.lock().await;
        assert!(
            !state
                .collections
                .get(collection_id)
                .is_some_and(|p| p.snapshot.active),
            "cannot forget progress for active collection {collection_id}"
        );
        state.pending.remove(collection_id);
        if state.collections.remove(collection_id).is_some() {
            // Supersede snapshots the layout may still hold if this namespace
            // is removed and later rejoined in the same app session.
            state.revision += 1;
            let _ = state.events.send(AppEvent::Progress(PipelineProgress {
                collection_id: collection_id.to_owned(),
                revision: state.revision,
                active: false,
                import: None,
            }));
        }
    }
}

/// Accounts for the paths belonging to one import request.
#[derive(Clone)]
pub struct ImportRequest {
    tracker: ProgressTracker,
    collection_id: String,
    id: u64,
}

impl ImportRequest {
    /// Settle one path. Call exactly once per path, after its final outcome.
    pub async fn settle(&self, searchable: bool, failure: Option<FailedFile>) {
        assert!(
            !searchable || failure.is_none(),
            "a failed path cannot be a new search result"
        );
        let mut state = self.tracker.state.lock().await;
        let collection = state.collection_mut(&self.collection_id);
        let remaining = collection
            .outstanding
            .get_mut(&self.id)
            .expect("settled path for a finished import request");
        *remaining -= 1;
        if *remaining == 0 {
            collection.outstanding.remove(&self.id);
        }
        let import = collection
            .snapshot
            .import
            .as_mut()
            .expect("import progress");
        import.done += 1;
        let first_result = searchable && !import.searchable;
        import.searchable |= searchable;
        if let Some(failure) = failure {
            match failure.kind {
                ImportFailureKind::Import => import.failed_to_import += 1,
                ImportFailureKind::Index => import.failed_to_index += 1,
            }
            collection.failures.push(failure);
        }
        import.active = !collection.outstanding.is_empty();
        let terminal = !import.active;
        if terminal {
            collection.readers.clear();
            import.reading = None;
        }
        collection.refresh_active();
        self.tracker
            .changed(&mut state, &self.collection_id, first_result || terminal);
    }

    /// Register a candidate for the reading detail. Drop the guard when extraction ends.
    pub async fn reading(&self, name: String) -> Reading {
        let mut state = self.tracker.state.lock().await;
        let collection = state.collection_mut(&self.collection_id);
        assert!(
            collection.outstanding.contains_key(&self.id),
            "reading for a finished import request"
        );
        let live = Arc::new(());
        let pages_read = Arc::new(AtomicUsize::new(0));
        collection.prune_readers();
        collection.readers.push(Reader {
            name,
            pages_read: pages_read.clone(),
            live: Arc::downgrade(&live),
        });
        self.tracker.schedule(&mut state, &self.collection_id);
        Reading {
            pages_read,
            _live: live,
        }
    }
}

/// A file remains eligible for reading detail only while this guard exists.
pub struct Reading {
    pages_read: Arc<AtomicUsize>,
    _live: Arc<()>,
}

impl Reading {
    /// Counter to update nonblockingly with the reported number of pages read.
    pub fn page_counter(&self) -> Arc<AtomicUsize> {
        self.pages_read.clone()
    }
}

async fn forward_progress(
    state: Arc<Mutex<State>>,
    mut updates: watch::Receiver<()>,
    cancel: CancellationToken,
) {
    let mut due = None;
    loop {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => break,
            _ = async { time::sleep_until(due.expect("scheduled flush")).await }, if due.is_some() => {
                due = state.lock().await.flush().then(|| Instant::now() + PROGRESS_FLUSH_INTERVAL);
            }
            update = updates.changed() => {
                if update.is_err() {
                    break;
                }
                due.get_or_insert_with(|| Instant::now() + PROGRESS_FLUSH_INTERVAL);
            }
        }
    }
    state.lock().await.flush();
}

#[cfg(test)]
mod tests {
    use super::*;

    const COLLECTION: &str = "collection";

    fn tracker() -> (ProgressTracker, mpsc::UnboundedReceiver<AppEvent>) {
        let (events_tx, events_rx) = mpsc::unbounded_channel();
        (
            ProgressTracker::new(events_tx, CancellationToken::new()),
            events_rx,
        )
    }

    fn snapshot(event: AppEvent) -> PipelineProgress {
        match event {
            AppEvent::Progress(progress) => progress,
            other => panic!("expected progress event, got {other:?}"),
        }
    }

    async fn next_progress(events: &mut mpsc::UnboundedReceiver<AppEvent>) -> PipelineProgress {
        snapshot(
            time::timeout(PROGRESS_FLUSH_INTERVAL * 2, events.recv())
                .await
                .expect("expected a progress event by the next flush")
                .expect("progress channel closed"),
        )
    }

    #[tokio::test]
    async fn overlapping_requests_merge_counts_and_retain_latest_failures() {
        let (progress, _) = tracker();
        let first = progress.begin_import(COLLECTION, 1).await;
        let first_snapshot = progress.get(COLLECTION).await.unwrap();
        let id = first_snapshot.import.unwrap().id;
        let second = progress.begin_import(COLLECTION, 3).await;
        first.settle(true, None).await;
        let import = progress.get(COLLECTION).await.unwrap().import.unwrap();
        assert_eq!((import.id, import.done, import.total), (id, 1, 4));
        assert!(import.active && import.searchable);

        second.settle(false, None).await; // An existing member isn't a failure.
        for (path, kind) in [
            ("parse.pdf", ImportFailureKind::Import),
            ("index.pdf", ImportFailureKind::Index),
        ] {
            second
                .settle(
                    false,
                    Some(FailedFile {
                        path: path.into(),
                        message: format!("failed {path}"),
                        kind,
                    }),
                )
                .await;
        }
        let retained = progress.get(COLLECTION).await.unwrap();
        assert!(retained.revision > first_snapshot.revision);
        assert!(!retained.is_active());
        assert_eq!(progress.get_all_active().await, vec![retained.clone()]);
        let import = retained.import.unwrap();
        assert_eq!((import.id, import.done, import.total), (id, 4, 4));
        assert!(!import.active && import.searchable);
        assert_eq!((import.failed_to_import, import.failed_to_index), (1, 1));
        let failures = progress.import_failures(COLLECTION, id).await;
        assert_eq!(failures.len(), 2);
        assert_eq!(failures[0].path.to_str(), Some("parse.pdf"));
        assert_eq!(failures[0].message, "failed parse.pdf");
        assert!(matches!(failures[0].kind, ImportFailureKind::Import));
        assert_eq!(failures[1].path.to_str(), Some("index.pdf"));
        assert!(matches!(failures[1].kind, ImportFailureKind::Index));

        let next = progress.begin_import(COLLECTION, 2).await;
        let import = progress.get(COLLECTION).await.unwrap().import.unwrap();
        assert_ne!(import.id, id);
        assert_eq!((import.done, import.total), (0, 2));
        assert!(import.active && !import.searchable);
        assert_eq!((import.failed_to_import, import.failed_to_index), (0, 0));
        assert!(progress.import_failures(COLLECTION, id).await.is_empty());
        next.settle(false, None).await;
        next.settle(false, None).await;
    }

    #[tokio::test]
    #[should_panic(expected = "settled path for a finished import request")]
    async fn completed_request_cannot_settle_another_requests_paths() {
        let (progress, _) = tracker();
        let first = progress.begin_import(COLLECTION, 1).await;
        let _second = progress.begin_import(COLLECTION, 1).await;
        first.settle(false, None).await;
        first.settle(false, None).await;
    }

    #[tokio::test(start_paused = true)]
    async fn fast_index_only_work_still_announces_idle() {
        let (progress, mut events) = tracker();
        progress.enqueue(COLLECTION, Stage::Index).await;
        progress.enqueue(COLLECTION, Stage::Index).await;
        progress.start(COLLECTION, Stage::Index).await;
        progress.finish_err(COLLECTION, Stage::Index).await;
        let start = snapshot(events.try_recv().expect("index became active"));
        assert!(start.is_active());
        assert!(start.import.is_none());
        assert!(events.try_recv().is_err(), "one job is still pending");
        progress.start(COLLECTION, Stage::Index).await;
        progress.finish_ok(COLLECTION, Stage::Index).await;
        let idle = snapshot(events.try_recv().expect("index became idle"));
        assert!(!idle.is_active());
        assert!(idle.import.is_none());
        assert!(idle.revision > start.revision);
        assert!(progress.get_all_active().await.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn import_milestones_do_not_wait_for_background_indexing() {
        let (progress, mut events) = tracker();
        progress.enqueue(COLLECTION, Stage::Index).await;
        let index = snapshot(events.try_recv().unwrap());
        let request = progress.begin_import(COLLECTION, 3).await;
        let started = snapshot(events.try_recv().unwrap());
        assert!(started.revision > index.revision);
        assert_eq!(started.import.as_ref().unwrap().done, 0);

        request.settle(false, None).await;
        assert!(events.try_recv().is_err());
        request.settle(true, None).await;
        let first_result = snapshot(events.try_recv().expect("first availability is immediate"));
        assert!(first_result.revision > started.revision);
        let import = first_result.import.unwrap();
        assert!(import.searchable && import.active);
        assert_eq!(import.done, 2);

        request.settle(false, None).await;
        let terminal = snapshot(events.try_recv().expect("terminal import is immediate"));
        assert!(terminal.revision > first_result.revision);
        assert!(terminal.is_active(), "background job is still pending");
        let import = terminal.import.unwrap();
        assert!(import.searchable && !import.active);
        assert_eq!(import.done, 3);

        progress.start(COLLECTION, Stage::Index).await;
        progress.finish_ok(COLLECTION, Stage::Index).await;
        let idle = snapshot(events.try_recv().expect("background job finished"));
        assert!(idle.revision > terminal.revision);
        assert!(!idle.is_active());
        assert_eq!(idle.import, Some(import));
        assert!(
            time::timeout(PROGRESS_FLUSH_INTERVAL * 2, events.recv())
                .await
                .is_err(),
            "coalescer must not emit a buffered snapshot after the milestones"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn routine_path_outcomes_coalesce_without_delaying_reads() {
        let (progress, mut events) = tracker();
        let request = progress.begin_import(COLLECTION, 1_000).await;
        let started = snapshot(events.try_recv().unwrap());
        let _overlapping = progress.begin_import(COLLECTION, 5).await;
        for _ in 0..999 {
            request.settle(false, None).await;
        }
        assert!(events.try_recv().is_err());
        let current = progress.get(COLLECTION).await.unwrap();
        assert!(current.revision > started.revision);
        let import = current.import.as_ref().unwrap();
        assert_eq!((import.done, import.total), (999, 1_005));
        // A milestone from another collection can overtake these deferred
        // changes, but events still arrive in revision order.
        progress.enqueue("other", Stage::Index).await;
        let other = snapshot(events.try_recv().unwrap());
        let emitted = next_progress(&mut events).await;
        assert!(emitted.revision > other.revision);
        assert_eq!(emitted.collection_id, COLLECTION);
        assert_eq!(emitted.import, current.import);
        assert!(time::timeout(PROGRESS_FLUSH_INTERVAL * 2, events.recv())
            .await
            .is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn reading_detail_sticks_to_one_reportable_file_and_ignores_late_pages() {
        let (progress, mut events) = tracker();
        let request = progress.begin_import(COLLECTION, 2).await;
        events.try_recv().unwrap();
        let left = request.reading("left.pdf".into()).await;
        let right = request.reading("right.pdf".into()).await;
        assert!(
            time::timeout(PROGRESS_FLUSH_INTERVAL * 2, events.recv())
                .await
                .is_err(),
            "do not invent page counts when the extractor has not reported any"
        );

        let right_pages = right.page_counter();
        right_pages.fetch_max(38, Ordering::Relaxed);
        let first = next_progress(&mut events).await;
        assert_eq!(
            first.import.unwrap().reading,
            Some(ReadingProgress {
                name: "right.pdf".into(),
                pages_read: 38,
            })
        );

        left.page_counter().fetch_max(400, Ordering::Relaxed);
        right_pages.fetch_max(39, Ordering::Relaxed);
        right_pages.fetch_max(40, Ordering::Relaxed);
        let sticky = next_progress(&mut events).await;
        assert!(sticky.revision > first.revision);
        assert_eq!(
            sticky.import.unwrap().reading,
            Some(ReadingProgress {
                name: "right.pdf".into(),
                pages_read: 40,
            })
        );

        drop(right);
        right_pages.fetch_max(900, Ordering::Relaxed);
        let handoff = next_progress(&mut events).await;
        assert!(handoff.revision > sticky.revision);
        assert_eq!(
            handoff.import.unwrap().reading,
            Some(ReadingProgress {
                name: "left.pdf".into(),
                pages_read: 400,
            })
        );
        assert_eq!(
            progress.get(COLLECTION).await.unwrap().revision,
            handoff.revision
        );

        drop(left);
        let cleared = next_progress(&mut events).await;
        assert!(cleared.revision > handoff.revision);
        assert!(cleared.import.unwrap().reading.is_none());
    }

    #[tokio::test]
    async fn forgetting_a_collection_does_not_reuse_revisions_or_import_ids() {
        let (progress, _) = tracker();
        let request = progress.begin_import(COLLECTION, 1).await;
        request.settle(false, None).await;
        let before = progress.get(COLLECTION).await.unwrap();
        progress.forget_collection(COLLECTION).await;
        assert!(progress.get(COLLECTION).await.is_none());
        assert!(progress.get_all_active().await.is_empty());
        let _request = progress.begin_import(COLLECTION, 1).await;
        let rejoined = progress.get(COLLECTION).await.unwrap();
        assert!(rejoined.revision > before.revision);
        assert_ne!(rejoined.import.unwrap().id, before.import.unwrap().id);
    }

    #[tokio::test]
    async fn snapshot_serializes_only_app_progress_fields() {
        let (progress, _) = tracker();
        let request = progress.begin_import(COLLECTION, 1).await;
        request.settle(true, None).await;
        let current = progress.get(COLLECTION).await.unwrap();
        assert_eq!(
            serde_json::to_value(&current).unwrap(),
            serde_json::json!({
                "collection_id": COLLECTION,
                "revision": current.revision,
                "active": false,
                "import": {
                    "id": current.import.unwrap().id,
                    "total": 1,
                    "done": 1,
                    "active": false,
                    "searchable": true,
                    "failed_to_import": 0,
                    "failed_to_index": 0,
                    "reading": null,
                },
            })
        );
    }
}
