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

use super::coverage::{Coverage, Outcome};
use super::{AppEvent, FailedFile};

const PROGRESS_FLUSH_INTERVAL: Duration = Duration::from_millis(50);

/// How current one side of the search projection is on this device.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchState {
    /// No outstanding changes or failures.
    #[default]
    Ready,
    /// Initial verification has not finished.
    Checking,
    /// A change is being projected.
    Updating,
    /// Some changes could not be projected.
    Incomplete,
    /// No usable search environment.
    Unavailable,
}

/// Index health and known coverage limits, independent of import progress.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchCoverage {
    /// Documents listing and filename search.
    pub catalog: SearchState,
    /// Research search, including selected evidence.
    pub evidence: SearchState,
    /// Known members awaiting a membership record.
    pub unnamed: usize,
    /// Active documents awaiting their selected content.
    pub waiting: usize,
    /// Active documents exceeding the search engine's position limit.
    pub partial: usize,
}

/// The current progress of a collection's pipeline.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PipelineProgress {
    /// Collection namespace.
    pub collection_id: String,
    /// The order of this snapshot relative to other progress snapshots.
    pub revision: u64,
    /// Latest background catalog change or change to retained failures, ordered across collections.
    /// Zero until the listing changes.
    pub listing_revision: u64,
    /// Whether import or background pipeline work is outstanding.
    pub active: bool,
    /// Search completeness on this device.
    pub search: SearchCoverage,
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
    /// Number of files that could not be imported.
    pub failed_to_import: usize,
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
    coverage: Coverage,
    last_emitted_revision: u64,
    background: usize,
    outstanding: HashMap<u64, usize>,
    failures: Vec<FailedFile>,
    readers: Vec<Reader>,
}

impl CollectionProgress {
    fn refresh_active(&mut self) -> bool {
        let active = !self.outstanding.is_empty()
            || self.background > 0
            || self.coverage.pending > 0
            || self.coverage.scanning;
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
    // Collection removal or a new import period must not reset the sequences.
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

    fn advance_listing(&mut self, id: &str) {
        // The next snapshot records this listing change.
        let revision = self.revision + 1;
        self.collection_mut(id).snapshot.listing_revision = revision;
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

/// Tracks import outcomes and outstanding background work across collections.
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

    pub(super) async fn update_search(&self, id: &str, change: impl FnOnce(&mut Coverage)) {
        let mut state = self.state.lock().await;
        let collection = state.collection_or_insert(id);
        change(&mut collection.coverage);
        let next = collection.coverage.snapshot();
        let active_changed = collection.refresh_active();
        let previous = collection.snapshot.search;
        if active_changed || previous != next {
            collection.snapshot.search = next;
            self.changed(
                &mut state,
                id,
                active_changed
                    || previous.catalog != next.catalog
                    || previous.evidence != next.evidence,
            );
        }
    }

    pub(super) async fn scan_failed(&self) {
        let mut state = self.state.lock().await;
        let ids = state
            .collections
            .iter()
            .filter(|(_, c)| c.coverage.scanning)
            .map(|(id, _)| id.clone())
            .collect::<Vec<_>>();
        for id in ids {
            let collection = state.collection_mut(&id);
            collection.coverage.scanning = false;
            collection.coverage.scan_failed = true;
            collection.snapshot.search = collection.coverage.snapshot();
            collection.refresh_active();
            self.changed(&mut state, &id, true);
        }
    }

    pub(super) async fn finish_index(&self, collection: &str, id: &str, outcome: Outcome) {
        self.update_search(collection, |search| {
            search.record(id, outcome);
            search.pending -= 1;
        })
        .await;
    }

    pub(super) async fn unresolved(&self) -> Vec<(iroh_docs::NamespaceId, String)> {
        let state = self.state.lock().await;
        let mut unresolved = Vec::new();
        for (collection, progress) in &state.collections {
            let Ok(ns) = collection.parse::<iroh_docs::NamespaceId>() else {
                continue;
            };
            unresolved.extend(progress.coverage.unresolved().map(|id| (ns, id.clone())));
        }
        unresolved
    }

    /// Register a nonempty import request, joining any outstanding requests in this collection.
    pub async fn begin_import(&self, collection_id: &str, total: usize) -> ImportRequest {
        assert!(total > 0, "an import request must have at least one path");
        let mut state = self.state.lock().await;
        state.next_request += 1;
        let id = state.next_request;
        let collection = state.collection_or_insert(collection_id);
        let new_period = collection.outstanding.is_empty();
        let cleared_failures = new_period && !collection.failures.is_empty();
        if new_period {
            collection.snapshot.import = Some(ImportProgress {
                id,
                total: 0,
                done: 0,
                active: true,
                failed_to_import: 0,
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
        if cleared_failures {
            state.advance_listing(collection_id);
        }
        self.changed(&mut state, collection_id, new_period);
        ImportRequest {
            tracker: self.clone(),
            collection_id: collection_id.to_owned(),
            id,
        }
    }

    /// Record one new outstanding background job, including queued work.
    pub async fn add_background(&self, collection_id: &str) {
        let mut state = self.state.lock().await;
        let collection = state.collection_or_insert(collection_id);
        collection.background += 1;
        if collection.refresh_active() {
            self.changed(&mut state, collection_id, true);
        }
    }

    /// Settle one outstanding background job, regardless of its outcome.
    pub async fn finish_background(&self, collection_id: &str) {
        let mut state = self.state.lock().await;
        let collection = state.collection_mut(collection_id);
        assert!(
            collection.background > 0,
            "pipeline invariant violated: finished background work with none outstanding for collection {collection_id}"
        );
        collection.background -= 1;
        if collection.refresh_active() {
            self.changed(&mut state, collection_id, true);
        }
    }

    /// Report a catalog change after a background index commit is acknowledged.
    pub(super) async fn catalog_changed(&self, collection_id: &str) {
        let mut state = self.state.lock().await;
        state.advance_listing(collection_id);
        self.changed(&mut state, collection_id, false);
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
            .filter(|p| p.active || p.import.is_some() || p.search != SearchCoverage::default())
            .cloned()
            .collect()
    }

    /// Get retained failures for the collection's current or latest import period.
    pub async fn import_failures(&self, collection_id: &str) -> Vec<FailedFile> {
        self.state
            .lock()
            .await
            .collections
            .get(collection_id)
            .map(|p| p.failures.clone())
            .unwrap_or_default()
    }

    /// Forget a collection's progress after all import and background work has drained.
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
                ..PipelineProgress::default()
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
    pub async fn settle(&self, failure: Option<FailedFile>) {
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
        let failed = failure.is_some();
        if let Some(failure) = failure {
            import.failed_to_import += 1;
            collection.failures.push(failure);
        }
        import.active = !collection.outstanding.is_empty();
        let terminal = !import.active;
        if terminal {
            collection.readers.clear();
            import.reading = None;
        }
        collection.refresh_active();
        if failed {
            state.advance_listing(&self.collection_id);
        }
        self.tracker
            .changed(&mut state, &self.collection_id, terminal);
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
    async fn overlapping_requests_share_one_period() {
        let (progress, _) = tracker();
        let first = progress.begin_import(COLLECTION, 1).await;
        let id = progress.get(COLLECTION).await.unwrap().import.unwrap().id;
        let second = progress.begin_import(COLLECTION, 1).await;
        first.settle(None).await;
        let current = progress.get(COLLECTION).await.unwrap();
        assert_eq!(
            current.listing_revision, 0,
            "settling a path without failure does not change the listing"
        );
        let import = current.import.unwrap();
        assert_eq!((import.id, import.done, import.total), (id, 1, 2));
        assert!(import.active);

        second.settle(None).await;
        let retained = progress.get(COLLECTION).await.unwrap();
        assert!(!retained.is_active());
        assert_eq!(progress.get_all_active().await, vec![retained.clone()]);
        let import = retained.import.unwrap();
        assert_eq!((import.id, import.done, import.total), (id, 2, 2));
        assert!(!import.active);
    }

    #[tokio::test]
    async fn adding_and_clearing_retained_failures_advances_the_listing_revision() {
        let (progress, _) = tracker();
        let request = progress.begin_import(COLLECTION, 2).await;
        let mut current = progress.get(COLLECTION).await.unwrap();
        for i in 0..2 {
            let path = format!("failed-{i}.pdf");
            request
                .settle(Some(FailedFile {
                    path: path.clone().into(),
                    message: format!("failed {path}"),
                }))
                .await;
            let next = progress.get(COLLECTION).await.unwrap();
            assert!(next.listing_revision > current.listing_revision);
            let failures = progress.import_failures(COLLECTION).await;
            assert_eq!(failures.len(), i + 1);
            assert_eq!(failures[i].path.to_str(), Some(path.as_str()));
            assert_eq!(failures[i].message, format!("failed {path}"));
            current = next;
        }
        let import = current.import.unwrap();
        assert_eq!(import.failed_to_import, 2);

        let _request = progress.begin_import(COLLECTION, 1).await;
        let next = progress.get(COLLECTION).await.unwrap();
        assert!(next.listing_revision > current.listing_revision);
        assert!(progress.import_failures(COLLECTION).await.is_empty());
    }

    #[tokio::test]
    #[should_panic(expected = "settled path for a finished import request")]
    async fn completed_request_cannot_settle_another_requests_paths() {
        let (progress, _) = tracker();
        let first = progress.begin_import(COLLECTION, 1).await;
        let _second = progress.begin_import(COLLECTION, 1).await;
        first.settle(None).await;
        first.settle(None).await;
    }

    #[tokio::test(start_paused = true)]
    async fn background_work_announces_active_and_idle() {
        let (progress, mut events) = tracker();
        progress.add_background(COLLECTION).await;
        let start = snapshot(events.try_recv().expect("background became active"));
        assert!(start.is_active());
        assert!(start.import.is_none());
        progress.add_background(COLLECTION).await;
        progress.finish_background(COLLECTION).await;
        assert!(events.try_recv().is_err(), "one job is still outstanding");

        progress.finish_background(COLLECTION).await;
        let idle = snapshot(events.try_recv().expect("background became idle"));
        assert!(!idle.is_active());
        assert!(idle.revision > start.revision);
        assert_eq!(idle.listing_revision, 0);
        assert!(progress.get_all_active().await.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn import_period_signals_do_not_wait_for_background_work() {
        let (progress, mut events) = tracker();
        progress.add_background(COLLECTION).await;
        let background = snapshot(events.try_recv().unwrap());
        let request = progress.begin_import(COLLECTION, 1).await;
        let started = snapshot(events.try_recv().expect("import started immediately"));
        assert!(started.revision > background.revision);
        assert!(started.import.unwrap().active);
        request.settle(None).await;

        let terminal = snapshot(events.try_recv().expect("import finished immediately"));
        assert!(terminal.revision > started.revision);
        assert_eq!(terminal.listing_revision, started.listing_revision);
        assert!(terminal.is_active(), "background job is still outstanding");
        assert!(!terminal.import.as_ref().unwrap().active);
        progress.finish_background(COLLECTION).await;
        let idle = snapshot(events.try_recv().expect("background job finished"));
        assert!(!idle.is_active());
        assert_eq!(idle.listing_revision, terminal.listing_revision);
        assert!(time::timeout(PROGRESS_FLUSH_INTERVAL * 2, events.recv())
            .await
            .is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn catalog_changes_coalesce_without_delaying_snapshot_reads() {
        let (progress, mut events) = tracker();
        progress.add_background(COLLECTION).await;
        let started = snapshot(events.try_recv().unwrap());
        progress.catalog_changed(COLLECTION).await;
        let first = progress.get(COLLECTION).await.unwrap();
        progress.catalog_changed(COLLECTION).await;
        let current = progress.get(COLLECTION).await.unwrap();
        assert!(first.listing_revision > started.listing_revision);
        assert!(current.listing_revision > first.listing_revision);
        assert!(current.is_active());
        assert!(current.import.is_none());
        assert!(events.try_recv().is_err());

        // A milestone can overtake deferred updates, but events remain ordered.
        progress.add_background("other").await;
        let other = snapshot(events.try_recv().unwrap());
        let emitted = next_progress(&mut events).await;
        assert!(emitted.revision > other.revision);
        assert_eq!(emitted.collection_id, COLLECTION);
        assert_eq!(emitted.listing_revision, current.listing_revision);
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
    async fn rejoining_does_not_reuse_revisions_or_import_ids() {
        let (progress, _) = tracker();
        let request = progress.begin_import(COLLECTION, 1).await;
        progress.catalog_changed(COLLECTION).await;
        request.settle(None).await;
        let before = progress.get(COLLECTION).await.unwrap();
        progress.forget_collection(COLLECTION).await;
        assert!(progress.get(COLLECTION).await.is_none());
        assert!(progress.get_all_active().await.is_empty());

        progress.add_background("other").await;
        progress.catalog_changed("other").await;
        let other = progress.get("other").await.unwrap();
        assert!(other.listing_revision > before.listing_revision);

        let _request = progress.begin_import(COLLECTION, 1).await;
        assert_eq!(progress.get(COLLECTION).await.unwrap().listing_revision, 0);
        progress.catalog_changed(COLLECTION).await;
        let rejoined = progress.get(COLLECTION).await.unwrap();
        assert!(rejoined.revision > before.revision);
        assert!(rejoined.listing_revision > other.listing_revision);
        assert_ne!(rejoined.import.unwrap().id, before.import.unwrap().id);
    }
}
