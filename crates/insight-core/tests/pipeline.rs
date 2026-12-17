//! Local publication and automatic indexing through the application boundary.

use std::collections::BTreeSet;
use std::time::Duration;

use insight_core::pipeline::PipelineProgress;
use insight_core::storage::EXTRACTION_PREFIX;
use insight_core::{search, AppEvent, AppState, Config};
use iroh_blobs::Hash;
use iroh_docs::NamespaceId;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::timeout;

const WAIT: Duration = Duration::from_secs(30);

async fn app() -> (
    tempfile::TempDir,
    AppState,
    mpsc::UnboundedReceiver<AppEvent>,
) {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let config = Config {
        data_dir: dir.to_path_buf(),
        iroh_dir: dir.join("iroh"),
        search_dir: dir.join("search"),
        conversations_dir: dir.join("conversations"),
        settings_file: dir.join("settings.json"),
    };
    config.ensure_dirs().unwrap();
    let (state, events) = AppState::new(config).await.unwrap();
    (temp, state, events)
}

async fn collection(state: &AppState, name: &str) -> NamespaceId {
    state.storage.create_collection(name).await.unwrap().0
}

struct BlockedWriter {
    release: oneshot::Sender<()>,
    task: JoinHandle<()>,
}

impl BlockedWriter {
    async fn hold(state: &AppState) -> Self {
        let (locked_tx, locked_rx) = oneshot::channel();
        let (release, release_rx) = oneshot::channel();
        let index = state.search_index.reader().clone();
        let task = tokio::task::spawn_blocking(move || {
            let _txn = index.write_txn().unwrap();
            locked_tx.send(()).unwrap();
            // Dropping the sender also releases the writer if the test unwinds.
            let _ = release_rx.blocking_recv();
        });
        timeout(WAIT, locked_rx)
            .await
            .expect("the test must acquire the index writer")
            .unwrap();
        Self { release, task }
    }

    async fn release(self) {
        self.release.send(()).unwrap();
        timeout(WAIT, self.task)
            .await
            .expect("the blocker must let go of the index writer")
            .unwrap();
    }
}

async fn wait_for_idle(
    events: &mut mpsc::UnboundedReceiver<AppEvent>,
    collection: &str,
) -> PipelineProgress {
    timeout(WAIT, async {
        loop {
            if let AppEvent::Progress(progress) =
                events.recv().await.expect("app event stream closed")
            {
                if progress.collection_id == collection && !progress.is_active() {
                    return progress;
                }
            }
        }
    })
    .await
    .expect("the collection pipeline did not go idle")
}

async fn wait_for_pipeline_idle(state: &AppState, collection: &str) {
    timeout(WAIT, async {
        while state
            .pipeline
            .get_progress(collection)
            .await
            .is_some_and(|progress| progress.is_active())
        {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("the collection pipeline did not go idle");
}

#[tokio::test(flavor = "multi_thread")]
async fn failed_files_are_not_published_and_do_not_discard_the_batch() {
    let (temp, state, mut events) = app().await;
    let ns = collection(&state, "Local").await;
    let good = temp.path().join("note.txt");
    let broken = temp.path().join("broken.pdf");
    let missing = temp.path().join("missing.txt");
    let good_bytes = b"published evidence";
    std::fs::write(&good, good_bytes).unwrap();
    let broken_bytes = b"not a PDF";
    std::fs::write(&broken, broken_bytes).unwrap();
    state
        .pipeline
        .import_files(ns, vec![broken.clone(), good, missing.clone()])
        .await
        .unwrap();
    let collection = ns.to_string();
    let failures = state.pipeline.get_import_failures(&collection).await;
    assert_eq!(failures.len(), 2);
    for path in [broken, missing] {
        assert!(failures
            .iter()
            .any(|failure| failure.path == path && !failure.message.is_empty()));
    }
    let progress = wait_for_idle(&mut events, &collection).await;
    let hits = state
        .research()
        .search(ns, "evidence", 0, 10)
        .await
        .unwrap()
        .hits;
    assert_eq!(
        hits.len(),
        1,
        "the published document is indexed in the background"
    );
    assert_eq!(hits[0].document_id, Hash::new(good_bytes).to_hex());

    assert!(progress.listing_revision > 0);
    let import = progress.import.unwrap();
    assert!(!import.active);
    assert_eq!((import.done, import.total), (3, 3));
    assert_eq!(import.failed_to_import, 2);
    let broken_id = Hash::new(broken_bytes).to_hex();
    assert!(
        !state
            .storage
            .has_document_member(ns, &broken_id)
            .await
            .unwrap(),
        "parser failure never published membership"
    );
    state.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn interrupted_staging_does_not_publish_on_restart() {
    let (temp, state, _events) = app().await;
    let ns = collection(&state, "Interrupted staging").await;
    let interrupted = temp.path().join("interrupted.txt");
    std::fs::write(&interrupted, b"unpublished source").unwrap();
    let prepared = state
        .storage
        .prepare_import(ns, &interrupted)
        .await
        .unwrap();
    let unpublished_id = prepared.document_id.clone();
    drop(prepared);
    let config = state.config.clone();
    state.shutdown().await.unwrap();
    drop(state);
    let (state, _events) = AppState::new(config).await.unwrap();
    state.restore_configs_from_settings().await.unwrap();
    wait_for_pipeline_idle(&state, &ns.to_string()).await;
    assert!(!state
        .storage
        .has_document_member(ns, &unpublished_id)
        .await
        .unwrap());
    assert!(
        state
            .storage
            .catalog_entries(ns)
            .await
            .unwrap()
            .iter()
            .all(|entry| !entry.key().starts_with(EXTRACTION_PREFIX.as_bytes())),
        "interrupted staging must not publish an orphan extraction"
    );
    state.shutdown().await.unwrap();
}

#[tokio::test]
async fn overlapping_same_hash_imports_keep_one_label_and_one_extraction() {
    let (temp, state, _events) = app().await;
    let ns = collection(&state, "Overlapping imports").await;
    let collection = ns.to_string();
    let left = temp.path().join("left.txt");
    let right = temp.path().join("right.txt");
    let bytes = b"identical source bytes";
    for path in [&left, &right] {
        std::fs::write(path, bytes).unwrap();
    }

    let (left, right) = timeout(WAIT, async {
        let left = state.pipeline.import_files(ns, vec![left]);
        let right = state.pipeline.import_files(ns, vec![right]);
        tokio::pin!(left, right);
        // Register both requests on this thread before yielding to import work.
        tokio::task::unconstrained(async {
            assert!(futures::poll!(&mut left).is_pending());
            assert!(futures::poll!(&mut right).is_pending());
            let progress = state.pipeline.get_progress(&collection).await.unwrap();
            let import = progress.import.unwrap();
            assert!(import.active);
            assert_eq!((import.total, import.done), (2, 0));
        })
        .await;
        tokio::join!(left, right)
    })
    .await
    .expect("both requests should settle");
    left.unwrap();
    right.unwrap();
    let progress = state.pipeline.get_progress(&collection).await.unwrap();
    let import = progress.import.unwrap();
    assert!(!import.active);
    assert_eq!(
        (import.total, import.done, import.failed_to_import),
        (2, 2, 0)
    );

    let id = Hash::new(bytes).to_hex();
    let head = state.storage.document_head(ns, &id).await.unwrap().unwrap();
    // The publication winner is not required to be the first submission.
    assert!(matches!(
        head.record.unwrap().name.as_str(),
        "left.txt" | "right.txt"
    ));
    assert_eq!(
        state
            .storage
            .extraction_history(ns, &id)
            .await
            .unwrap()
            .len(),
        1,
        "the duplicate cannot publish another extraction"
    );

    state.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn import_finishes_with_a_readable_publication_while_the_index_writer_is_blocked() {
    let (temp, state, mut events) = app().await;
    let ns = collection(&state, "Blocked search writer").await;
    let collection = ns.to_string();
    let path = temp.path().join("note.txt");
    let bytes = b"evidence before indexing";
    std::fs::write(&path, bytes).unwrap();

    let blocker = BlockedWriter::hold(&state).await;
    timeout(WAIT, state.pipeline.import_files(ns, vec![path]))
        .await
        .expect("the import must not wait for the writer")
        .unwrap();
    let id = Hash::new(bytes).to_hex();
    let stored = state
        .research()
        .extraction(ns, &id, None, &[])
        .await
        .unwrap();
    assert!(stored.markdown.contains("evidence before indexing"));
    let progress = state.pipeline.get_progress(&collection).await.unwrap();
    assert!(progress.active, "index work is still outstanding");
    assert_eq!(progress.listing_revision, 0, "nothing has committed yet");
    let import = progress.import.unwrap();
    assert!(!import.active);
    assert_eq!((import.done, import.total), (1, 1));
    assert_eq!(import.failed_to_import, 0);

    blocker.release().await;
    let idle = wait_for_idle(&mut events, &collection).await;
    assert!(idle.listing_revision > progress.listing_revision);
    assert_eq!(idle.import, Some(import));
    let hits = state
        .research()
        .search(ns, "evidence", 0, 10)
        .await
        .unwrap()
        .hits;
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].document_id, id);
    assert_eq!(hits[0].revision, stored.revision);
    state.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn graceful_shutdown_indexes_every_acknowledged_import_before_reopen() {
    const COUNT: usize = 25;
    let (temp, state, mut events) = app().await;
    let ns = collection(&state, "Import before shutdown").await;
    let collection = ns.to_string();
    let (paths, ids): (Vec<_>, BTreeSet<_>) = (0..COUNT)
        .map(|i| {
            let path = temp.path().join(format!("note-{i}.txt"));
            let contents = format!("published evidence for note {i}");
            std::fs::write(&path, &contents).unwrap();
            (path, Hash::new(contents.as_bytes()).to_hex())
        })
        .unzip();

    let blocker = BlockedWriter::hold(&state).await;
    timeout(WAIT, state.pipeline.import_files(ns, paths))
        .await
        .expect("the import batch must be acknowledged while the writer is blocked")
        .unwrap();

    let config = state.config.clone();
    timeout(WAIT, async {
        let shutdown = state.shutdown();
        tokio::pin!(shutdown);
        // Start shutdown before unlocking LMDB; do not let the pipeline go idle first.
        assert!(futures::poll!(&mut shutdown).is_pending());
        blocker.release().await;
        shutdown.await
    })
    .await
    .expect("graceful shutdown must finish once the writer is released")
    .unwrap();
    drop(state);
    wait_for_idle(&mut events, &collection).await;

    // Read the persisted index directly on reopen, before starting watchers.
    let (state, _events) = AppState::new(config).await.unwrap();
    let catalog = search::catalog_window(
        state.search_index.reader(),
        &collection,
        false,
        "",
        0,
        COUNT,
        None,
    )
    .unwrap();
    // This term is present in every body and in none of the filenames.
    let result = search::search_index(
        state.search_index.reader(),
        search::SearchParams {
            query: "evidence",
            collection_id: &collection,
            offset: 0,
            limit: COUNT,
        },
    )
    .unwrap();
    state.shutdown().await.unwrap();

    assert_eq!(
        (catalog.total, result.total_hits),
        (COUNT, COUNT),
        "reopened catalog rows and body search hits must cover every acknowledged import"
    );
    let catalog_ids: BTreeSet<_> = catalog.documents.into_iter().map(|row| row.id).collect();
    let hit_ids: BTreeSet<_> = result.hits.into_iter().map(|hit| hit.document_id).collect();
    assert_eq!(catalog_ids, ids);
    assert_eq!(hit_ids, ids);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn restoring_a_catalog_only_row_queues_its_retained_evidence() {
    let (temp, state, mut events) = app().await;
    let ns = collection(&state, "Retained evidence").await;
    let path = temp.path().join("note.txt");
    let bytes = b"retained evidence";
    std::fs::write(&path, bytes).unwrap();
    state.pipeline.import_files(ns, vec![path]).await.unwrap();
    let id = &Hash::new(bytes).to_hex();
    let collection = ns.to_string();
    wait_for_idle(&mut events, &collection).await;
    let stored = state
        .research()
        .extraction(ns, id, None, &[])
        .await
        .unwrap();

    // Simulate a lost row while the document is in trash. Verification can
    // recover the catalog entry without indexing the trashed evidence.
    state.storage.trash_document(ns, id).await.unwrap();
    assert!(state
        .search_index
        .delete_documents(collection.clone(), vec![id.clone()])
        .await
        .unwrap());
    state.watch_namespace(ns).await.unwrap();
    wait_for_pipeline_idle(&state, &collection).await;
    let trashed = search::catalog_window(
        state.search_index.reader(),
        &collection,
        true,
        "",
        0,
        10,
        None,
    )
    .unwrap();
    assert_eq!(trashed.total, 1);
    assert_eq!(&trashed.documents[0].id, id);
    assert!(!trashed.documents[0].is_active());

    state.pipeline.restore_document(ns, id).await.unwrap();
    let page = search::catalog_window(
        state.search_index.reader(),
        &collection,
        false,
        "",
        0,
        10,
        None,
    )
    .unwrap();
    assert_eq!(page.total, 1);
    assert_eq!(&page.documents[0].id, id);

    wait_for_pipeline_idle(&state, &collection).await;
    let result = state
        .research()
        .search(ns, "evidence", 0, 10)
        .await
        .unwrap();
    assert_eq!(result.total_hits, 1);
    assert_eq!(&result.hits[0].document_id, id);
    assert_eq!(result.hits[0].revision, stored.revision);
    state.shutdown().await.unwrap();
}

#[tokio::test]
async fn removing_a_collection_cancels_the_pending_import_and_deletes_search_records() {
    let (temp, state, mut events) = app().await;
    let ns = collection(&state, "Remove during import").await;
    let collection = ns.to_string();
    let existing = temp.path().join("existing.txt");
    let pending = temp.path().join("pending.txt");
    let existing_bytes = b"existing evidence";
    std::fs::write(&existing, existing_bytes).unwrap();
    std::fs::write(&pending, b"different evidence").unwrap();
    // An admitted import still publishes and indexes after the caller drops it.
    tokio::task::unconstrained(async {
        let request = state.pipeline.import_files(ns, vec![existing]);
        tokio::pin!(request);
        assert!(futures::poll!(&mut request).is_pending());
    })
    .await;
    wait_for_idle(&mut events, &collection).await;
    let indexed = search::indexed_document_ids(state.search_index.reader(), &collection).unwrap();
    assert_eq!(indexed.len(), 1);
    assert!(indexed.contains(&Hash::new(existing_bytes).to_hex()));

    let (result, removed) = timeout(WAIT, async {
        let request = state.pipeline.import_files(ns, vec![pending.clone()]);
        let removal = state.remove_collection(ns);
        tokio::pin!(request, removal);
        // Admit the request, then begin removal before the current-thread
        // runtime can run the request's file work. This is cancellation of an
        // accepted request, not rejection of a submission made after removal.
        tokio::task::unconstrained(async {
            assert!(futures::poll!(&mut request).is_pending());
            let progress = state.pipeline.get_progress(&collection).await.unwrap();
            let import = progress.import.unwrap();
            assert!(import.active);
            assert_eq!((import.total, import.done), (1, 0));
            assert!(futures::poll!(&mut removal).is_pending());
        })
        .await;
        tokio::join!(request, removal)
    })
    .await
    .expect("the cancelled request and removal must both settle");
    result.unwrap();
    removed.unwrap();
    // Removal forgets retained progress, but the admitted request settles first.
    let cancelled = wait_for_idle(&mut events, &collection)
        .await
        .import
        .unwrap();
    assert!(!cancelled.active);
    assert_eq!(
        (cancelled.done, cancelled.total, cancelled.failed_to_import),
        (1, 1, 1)
    );

    assert!(state
        .pipeline
        .import_files(ns, vec![pending])
        .await
        .is_err());
    assert!(state.pipeline.get_progress(&collection).await.is_none());
    assert!(!state.storage.collection_exists(ns).await.unwrap());
    assert!(
        search::indexed_document_ids(state.search_index.reader(), &collection)
            .unwrap()
            .is_empty()
    );
    state.shutdown().await.unwrap();
}
