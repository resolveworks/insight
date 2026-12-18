//! Coalesce changes by document. One writer observes storage, updates milli
//! and records the result before the next batch can be chosen.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use iroh_docs::NamespaceId;
use tokio::sync::{Mutex, Notify};

use super::{coverage::Coverage, ProgressTracker};

#[derive(Default)]
struct State {
    collections: HashMap<NamespaceId, Coverage>,
    closed: HashSet<NamespaceId>,
    check_gaps: bool,
    stopping: bool,
    cancelled: bool,
}

/// Shared by the reconciliation worker and producers of collection changes.
#[derive(Clone)]
pub struct IndexQueue {
    state: Arc<Mutex<State>>,
    pub(super) ready: Arc<Notify>,
    pub(super) writer: Arc<Mutex<()>>,
    pub(super) progress: ProgressTracker,
}

impl IndexQueue {
    /// Build a queue that reports to `progress`.
    pub fn new(progress: ProgressTracker) -> Self {
        Self {
            state: Arc::default(),
            ready: Arc::default(),
            writer: Arc::default(),
            progress,
        }
    }

    pub(super) async fn update(&self, ns: NamespaceId, change: impl FnOnce(&mut Coverage)) {
        let mut state = self.state.lock().await;
        if state.cancelled || state.closed.contains(&ns) {
            return;
        }
        let coverage = state.collections.entry(ns).or_default();
        change(coverage);
        self.progress
            .update_search(&ns.to_string(), coverage.snapshot(), coverage.busy())
            .await;
        self.ready.notify_one();
    }

    /// Queue a document for reconciliation unless one is already waiting.
    pub async fn enqueue(&self, ns: NamespaceId, id: String) {
        self.update(ns, |c| {
            c.dirty.insert(id);
        })
        .await;
    }

    /// All collections share one blob store. Revisit only unresolved records,
    /// after a running write has reported any gaps it encountered.
    pub(super) async fn content_changed(&self) {
        self.state.lock().await.check_gaps = true;
        self.ready.notify_one();
    }

    pub(super) async fn observation_failed(&self, ns: NamespaceId) {
        self.update(ns, |c| c.observing_failed = true).await;
    }

    pub(super) async fn scan_failed(&self) {
        for (ns, c) in &mut self.state.lock().await.collections {
            if c.scanning {
                c.scanning = false;
                c.scan_failed = true;
                self.progress
                    .update_search(&ns.to_string(), c.snapshot(), c.busy())
                    .await;
            }
        }
    }

    /// Exclude the current writer and discard outstanding work for this collection.
    pub async fn close_collection(&self, ns: NamespaceId) {
        let _writer = self.writer.lock().await;
        let mut state = self.state.lock().await;
        state.closed.insert(ns);
        if state.collections.remove(&ns).is_some() {
            self.progress
                .update_search(&ns.to_string(), Default::default(), false)
                .await;
        }
    }

    /// Allow a rejoined collection to enqueue again.
    pub async fn open_collection(&self, ns: NamespaceId) {
        self.state.lock().await.closed.remove(&ns);
    }

    // Called with the writer held. Only dirty IDs need to be taken out: a
    // concurrent notification must not be lost when the write completes.
    pub(super) async fn next(&self, limit: usize) -> Work {
        let mut state = self.state.lock().await;
        loop {
            for (&ns, c) in &mut state.collections {
                if !c.dirty.is_empty() {
                    c.writing = true;
                    let ids = (0..limit).map_while(|_| c.dirty.pop_first()).collect();
                    return Work::Catalog(ns, ids);
                }
            }
            for (&ns, c) in &state.collections {
                if !c.missing.is_empty() {
                    let revisions = c
                        .missing
                        .iter()
                        .take(limit)
                        .map(|(id, rev)| (id.clone(), rev.clone()))
                        .collect();
                    return Work::Text(ns, revisions);
                }
            }
            if !std::mem::take(&mut state.check_gaps) {
                return if state.stopping {
                    Work::Stop
                } else {
                    Work::Idle
                };
            }
            for (ns, c) in &mut state.collections {
                c.content_changed();
                if c.busy() {
                    self.progress
                        .update_search(&ns.to_string(), c.snapshot(), true)
                        .await;
                }
            }
        }
    }

    /// Drain after the last producer has stopped.
    pub(super) async fn close(&self) {
        self.state.lock().await.stopping = true;
        self.ready.notify_one();
    }

    pub(super) async fn cancel(&self) {
        let mut state = self.state.lock().await;
        state.cancelled = true;
        for (ns, _) in state.collections.drain() {
            self.progress
                .update_search(&ns.to_string(), Default::default(), false)
                .await;
        }
    }
}

pub(super) enum Work {
    Catalog(NamespaceId, Vec<String>),
    Text(NamespaceId, Vec<(String, String)>),
    Idle,
    Stop,
}
