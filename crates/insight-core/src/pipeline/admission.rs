//! Admission and lifetime barriers for local collection operations.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use iroh_docs::NamespaceId;
use tokio::sync::{OwnedRwLockReadGuard, RwLock};
use tokio_util::sync::CancellationToken;

/// Tracks operations through cancellation and collection teardown without
/// serializing the operations themselves.
pub(super) struct LocalOperations {
    cancel: CancellationToken,
    collections: Mutex<HashMap<NamespaceId, CollectionGeneration>>,
}

struct CollectionGeneration {
    cancel: CancellationToken,
    active: Arc<RwLock<()>>,
}

impl CollectionGeneration {
    fn new(parent: &CancellationToken) -> Self {
        Self {
            cancel: parent.child_token(),
            active: Arc::new(RwLock::new(())),
        }
    }
}

/// Keeps the operation registered until it is no longer using the collection.
pub(super) struct LocalOperation {
    cancel: CancellationToken,
    _active: OwnedRwLockReadGuard<()>,
}

impl LocalOperation {
    /// Observe cancellation when this collection closes or the pipeline stops.
    pub(super) fn cancel(&self) -> &CancellationToken {
        &self.cancel
    }
}

/// A barrier for the closed generation, independent of any later reopen.
pub(super) struct ClosedCollection(Arc<RwLock<()>>);

impl ClosedCollection {
    /// Wait for every operation admitted to this generation to drop its guard.
    pub(super) async fn wait(self) {
        drop(self.0.write().await);
    }
}

impl LocalOperations {
    /// Use the pipeline's shutdown token as the parent of each generation.
    pub(super) fn new(cancel: CancellationToken) -> Self {
        Self {
            cancel,
            collections: Mutex::new(HashMap::new()),
        }
    }

    /// Admit an operation, including in a collection that was never watched.
    pub(super) fn enter(&self, namespace_id: NamespaceId) -> anyhow::Result<LocalOperation> {
        let mut collections = self
            .collections
            .lock()
            .expect("local operations lock poisoned");
        anyhow::ensure!(!self.cancel.is_cancelled(), "the pipeline is shutting down");
        let generation = collections
            .entry(namespace_id)
            .or_insert_with(|| CollectionGeneration::new(&self.cancel));
        anyhow::ensure!(
            !generation.cancel.is_cancelled(),
            "local operations are closed for collection {namespace_id}"
        );
        // Admission and closure share the map lock. A writer can only wait on
        // a closed generation, so here the read guard is immediately available.
        let active = generation
            .active
            .clone()
            .try_read_owned()
            .expect("an open collection generation has no drain pending");
        Ok(LocalOperation {
            cancel: generation.cancel.clone(),
            _active: active,
        })
    }

    /// Close admission and cancel operations before returning their barrier.
    pub(super) fn close_collection(&self, namespace_id: NamespaceId) -> ClosedCollection {
        let mut collections = self
            .collections
            .lock()
            .expect("local operations lock poisoned");
        let generation = collections
            .entry(namespace_id)
            .or_insert_with(|| CollectionGeneration::new(&self.cancel));
        generation.cancel.cancel();
        ClosedCollection(generation.active.clone())
    }

    /// Reopen a drained generation, without disturbing an already open one.
    pub(super) fn open_collection(&self, namespace_id: NamespaceId) -> anyhow::Result<()> {
        let mut collections = self
            .collections
            .lock()
            .expect("local operations lock poisoned");
        anyhow::ensure!(!self.cancel.is_cancelled(), "the pipeline is shutting down");
        if let Some(generation) = collections.get_mut(&namespace_id) {
            if generation.cancel.is_cancelled() {
                anyhow::ensure!(
                    generation.active.try_write().is_ok(),
                    "local operations are still draining for collection {namespace_id}"
                );
                *generation = CollectionGeneration::new(&self.cancel);
            }
        }
        Ok(())
    }

    /// After pipeline cancellation, wait for all previously admitted operations.
    pub(super) async fn drain(&self) {
        assert!(
            self.cancel.is_cancelled(),
            "cancel the pipeline before draining"
        );
        let barriers: Vec<_> = self
            .collections
            .lock()
            .expect("local operations lock poisoned")
            .values()
            .map(|generation| ClosedCollection(generation.active.clone()))
            .collect();
        for barrier in barriers {
            barrier.wait().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::poll;

    #[tokio::test]
    async fn collection_close_cancels_and_waits_only_for_its_operations() {
        let operations = LocalOperations::new(CancellationToken::new());
        let first = NamespaceId::from([1; 32]);
        let second = NamespaceId::from([2; 32]);
        let first_op = operations.enter(first).unwrap();
        let another_op = operations.enter(first).unwrap();
        let second_op = operations.enter(second).unwrap();

        let mut drained = Box::pin(operations.close_collection(first).wait());
        assert!(first_op.cancel().is_cancelled());
        assert!(another_op.cancel().is_cancelled());
        assert!(operations.enter(first).is_err());
        assert!(operations.open_collection(first).is_err());
        assert!(!second_op.cancel().is_cancelled());
        assert!(operations.enter(second).is_ok());
        assert!(poll!(drained.as_mut()).is_pending());

        drop(first_op);
        assert!(poll!(drained.as_mut()).is_pending());
        drop(another_op);
        assert!(poll!(drained.as_mut()).is_ready());
        assert!(operations.enter(first).is_err());

        operations.open_collection(first).unwrap();
        let reopened_op = operations.enter(first).unwrap();
        operations.open_collection(first).unwrap();
        assert!(!reopened_op.cancel().is_cancelled());
        let _closed_again = operations.close_collection(first);
        assert!(reopened_op.cancel().is_cancelled());
        assert!(!second_op.cancel().is_cancelled());
    }

    #[tokio::test]
    async fn a_closed_generation_barrier_does_not_wait_on_a_reopen() {
        let operations = LocalOperations::new(CancellationToken::new());
        let namespace = NamespaceId::from([1; 32]);
        let closed = operations.close_collection(namespace);
        assert!(operations.enter(namespace).is_err());

        operations.open_collection(namespace).unwrap();
        let reopened = operations.enter(namespace).unwrap();
        assert!(poll!(Box::pin(closed.wait()).as_mut()).is_ready());
        assert!(!reopened.cancel().is_cancelled());
    }

    #[tokio::test]
    async fn pipeline_cancel_rejects_all_admission_and_drains_all_namespaces() {
        let cancel = CancellationToken::new();
        let operations = LocalOperations::new(cancel.clone());
        let first = NamespaceId::from([1; 32]);
        let second = NamespaceId::from([2; 32]);
        let unwatched = NamespaceId::from([3; 32]);
        let first_op = operations.enter(first).unwrap();
        let second_op = operations.enter(second).unwrap();
        let _closed = operations.close_collection(second);

        cancel.cancel();
        assert!(first_op.cancel().is_cancelled());
        assert!(second_op.cancel().is_cancelled());
        assert!(operations.enter(first).is_err());
        assert!(operations.enter(unwatched).is_err());
        assert!(operations.open_collection(unwatched).is_err());

        let mut drained = Box::pin(operations.drain());
        assert!(poll!(drained.as_mut()).is_pending());
        drop(first_op);
        assert!(poll!(drained.as_mut()).is_pending());
        drop(second_op);
        assert!(poll!(drained.as_mut()).is_ready());
        assert!(operations.open_collection(second).is_err());
    }
}
