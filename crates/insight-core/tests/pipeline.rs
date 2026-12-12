//! Local publication and automatic indexing through the application boundary.

use std::collections::BTreeSet;
use std::time::Duration;

use insight_core::ocr::OcrPreferences;
use insight_core::pipeline::PipelineProgress;
use insight_core::{search, AppEvent, AppState, Config};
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
    let config = Config {
        data_dir: temp.path().to_path_buf(),
        iroh_dir: temp.path().join("iroh"),
        search_dir: temp.path().join("search"),
        conversations_dir: temp.path().join("conversations"),
        settings_file: temp.path().join("settings.json"),
    };
    config.ensure_dirs().unwrap();
    let (state, events) = AppState::new(config).await.unwrap();
    (temp, state, events)
}

async fn collection(state: &AppState, name: &str) -> NamespaceId {
    state
        .storage
        .read()
        .await
        .create_collection(name)
        .await
        .unwrap()
        .0
}

struct BlockedWriter {
    release: oneshot::Sender<()>,
    task: JoinHandle<()>,
}

impl BlockedWriter {
    async fn hold(state: &AppState) -> Self {
        let (locked_tx, locked_rx) = oneshot::channel();
        let (release, release_rx) = oneshot::channel();
        let index = state.search.clone();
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

async fn wait_for_pending_import(
    events: &mut mpsc::UnboundedReceiver<AppEvent>,
    collection: &str,
    total: usize,
    after_revision: u64,
) {
    timeout(WAIT, async {
        loop {
            let event = events.recv().await.expect("app event stream closed");
            if let AppEvent::Progress(progress) = event {
                if progress.collection_id == collection
                    && progress.revision > after_revision
                    && progress.active
                    && progress.import.as_ref().is_some_and(|import| {
                        import.active && import.total == total && import.done == 0
                    })
                {
                    break;
                }
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("expected a pending import of {total} paths in {collection}"));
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

#[tokio::test(flavor = "multi_thread")]
async fn only_completed_imports_are_shared_and_additional_extraction_is_explicit() {
    let (temp, state, mut events) = app().await;
    let ns = collection(&state, "Local").await;
    let good = temp.path().join("note.txt");
    let broken = temp.path().join("broken.pdf");
    let missing = temp.path().join("missing.txt");
    std::fs::write(&good, b"published evidence").unwrap();
    std::fs::write(&broken, b"not a PDF").unwrap();
    let report = state
        .pipeline
        .import_files(ns, vec![broken.clone(), good.clone(), missing.clone()])
        .await;
    assert_eq!(report.failed.len(), 2);
    for path in [broken, missing] {
        assert!(report
            .failed
            .iter()
            .any(|failure| failure.path == path && !failure.message.is_empty()));
    }
    assert_eq!(report.imported.len(), 1);
    assert_eq!(report.imported[0].path, good);
    assert!(!report.imported[0].duplicate);
    let id = &report.imported[0].document_id;
    let progress = wait_for_idle(&mut events, &ns.to_string()).await;
    let hits = state
        .research()
        .search(ns, "evidence", 10)
        .await
        .unwrap()
        .hits;
    assert_eq!(
        hits.len(),
        1,
        "the published document is indexed in the background"
    );
    assert_eq!(&hits[0].document_id, id);

    assert!(progress.listing_revision > 0);
    let import = progress.import.unwrap();
    assert!(!import.active);
    assert_eq!((import.done, import.total), (3, 3));
    assert_eq!(import.failed_to_import, 2);
    let roots = state
        .storage
        .read()
        .await
        .extraction_roots(ns)
        .await
        .unwrap();
    assert_eq!(roots.len(), 1);
    let first = roots[0].1.clone();
    assert_eq!(hits[0].revision, first);
    let heads = state.storage.read().await.document_heads(ns).await.unwrap();
    assert_eq!(heads.len(), 1, "parser failure never published membership");
    assert_eq!(heads[0].revision(), Some(first.as_str()));
    assert_eq!(
        state
            .storage
            .read()
            .await
            .original(ns, id)
            .await
            .unwrap()
            .unwrap(),
        b"published evidence"
    );
    state
        .pipeline
        .create_extraction(ns, id, OcrPreferences::default())
        .await
        .unwrap();
    assert_eq!(
        state
            .storage
            .read()
            .await
            .extraction_roots(ns)
            .await
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        state
            .storage
            .read()
            .await
            .document_head(ns, id)
            .await
            .unwrap()
            .unwrap()
            .revision(),
        Some(first.as_str())
    );
    state.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn successfully_empty_extraction_is_published_and_failed_staging_is_not_resumed() {
    let (temp, state, _events) = app().await;
    let ns = collection(&state, "Empty").await;
    let blank = temp.path().join("blank.pdf");
    std::fs::write(&blank, include_bytes!("fixtures/blank.pdf")).unwrap();
    let report = state.pipeline.import_files(ns, vec![blank]).await;
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    let head = state
        .storage
        .read()
        .await
        .document_head(ns, &report.imported[0].document_id)
        .await
        .unwrap()
        .unwrap();
    let evidence = state
        .storage
        .read()
        .await
        .evidence(ns, &head)
        .await
        .unwrap()
        .unwrap();
    assert!(evidence.text.is_empty());
    let interrupted = temp.path().join("interrupted.txt");
    std::fs::write(&interrupted, b"unpublished source").unwrap();
    let prepared = state
        .storage
        .read()
        .await
        .prepare_import(ns, &interrupted)
        .await
        .unwrap();
    let unpublished_id = prepared.document_id.clone();
    drop(prepared);
    let config = state.config.clone();
    state.shutdown().await.unwrap();
    drop(state);
    let (state, mut events) = AppState::new(config).await.unwrap();
    state.restore_configs_from_settings().await.unwrap();
    timeout(WAIT, async {
        loop {
            if let AppEvent::CollectionInvalidated { namespace } = events.recv().await.unwrap() {
                if namespace == ns {
                    break;
                }
            }
        }
    })
    .await
    .expect("startup catalog acquisition should finish");
    assert!(state
        .storage
        .read()
        .await
        .document_head(ns, &unpublished_id)
        .await
        .unwrap()
        .is_none());
    assert_eq!(
        state
            .storage
            .read()
            .await
            .extraction_roots(ns)
            .await
            .unwrap()
            .len(),
        1
    );
    state.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn overlapping_same_hash_imports_keep_one_label_and_one_extraction() {
    let (temp, state, mut events) = app().await;
    let ns = collection(&state, "Overlapping imports").await;
    let collection = ns.to_string();
    let left = temp.path().join("left.txt");
    let right = temp.path().join("right.txt");
    for path in [&left, &right] {
        std::fs::write(path, b"identical source bytes").unwrap();
    }

    // Hold storage so both requests register before either can finish a path.
    let storage_gate = state.storage.write().await;
    let import = |path| {
        let pipeline = state.pipeline.clone();
        tokio::spawn(async move { pipeline.import_files(ns, vec![path]).await })
    };
    let left_request = import(left);
    let right_request = import(right);
    wait_for_pending_import(&mut events, &collection, 2, 0).await;
    drop(storage_gate);

    let (left_report, right_report) =
        timeout(WAIT, async { tokio::join!(left_request, right_request) })
            .await
            .expect("both requests should settle");
    let left_report = left_report.unwrap();
    let right_report = right_report.unwrap();
    assert!(left_report.failed.is_empty(), "{:?}", left_report.failed);
    assert!(right_report.failed.is_empty(), "{:?}", right_report.failed);
    assert_eq!(left_report.imported.len(), 1);
    assert_eq!(right_report.imported.len(), 1);
    let left_result = &left_report.imported[0];
    let right_result = &right_report.imported[0];
    assert_eq!(left_result.document_id, right_result.document_id);
    assert_ne!(left_result.duplicate, right_result.duplicate);
    // The publication winner is not required to be the first submission.
    let winner = if left_result.duplicate {
        right_result
    } else {
        left_result
    };
    let id = &winner.document_id;
    let (head, roots) = {
        let storage = state.storage.read().await;
        let heads = storage.document_heads(ns).await.unwrap();
        assert_eq!(heads.len(), 1);
        (
            heads.into_iter().next().unwrap(),
            storage.extraction_roots(ns).await.unwrap(),
        )
    };
    assert_eq!(&head.id, id);
    assert!(head.is_active());
    assert_eq!(
        head.record.as_ref().unwrap().name.as_str(),
        winner.path.file_name().unwrap().to_str().unwrap(),
    );
    assert_eq!(
        roots.len(),
        1,
        "the duplicate cannot publish another extraction"
    );
    assert_eq!(&roots[0].0, id);
    assert_eq!(head.revision(), Some(roots[0].1.as_str()));

    state.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn import_finishes_with_a_readable_publication_while_the_index_writer_is_blocked() {
    let (temp, state, mut events) = app().await;
    let ns = collection(&state, "Blocked search writer").await;
    let collection = ns.to_string();
    let path = temp.path().join("note.txt");
    std::fs::write(&path, b"evidence before indexing").unwrap();

    let blocker = BlockedWriter::hold(&state).await;
    let report = timeout(WAIT, state.pipeline.import_files(ns, vec![path]))
        .await
        .expect("the import must not wait for the writer");
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    assert_eq!(report.imported.len(), 1);
    assert!(!report.imported[0].duplicate);
    let id = &report.imported[0].document_id;
    let stored = state
        .research()
        .extraction(ns, id, None, &[])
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
        .search(ns, "evidence", 10)
        .await
        .unwrap()
        .hits;
    assert_eq!(hits.len(), 1);
    assert_eq!(&hits[0].document_id, id);
    assert_eq!(hits[0].revision, stored.revision);
    state.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn graceful_shutdown_indexes_every_acknowledged_import_before_reopen() {
    const COUNT: usize = 25;
    let (temp, state, mut events) = app().await;
    let ns = collection(&state, "Import before shutdown").await;
    let collection = ns.to_string();
    let paths = (0..COUNT)
        .map(|i| {
            let path = temp.path().join(format!("note-{i}.txt"));
            std::fs::write(&path, format!("published evidence for note {i}")).unwrap();
            path
        })
        .collect();

    let blocker = BlockedWriter::hold(&state).await;
    let report = timeout(WAIT, state.pipeline.import_files(ns, paths))
        .await
        .expect("the import batch must be acknowledged while the writer is blocked");
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    assert_eq!(report.imported.len(), COUNT);
    assert!(report.imported.iter().all(|file| !file.duplicate));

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
    let catalog =
        search::catalog_window(&state.search, &collection, false, "", 0, COUNT, None).unwrap();
    // This term is present in every body and in none of the filenames.
    let result = state
        .research()
        .search(ns, "evidence", COUNT)
        .await
        .unwrap();
    state.shutdown().await.unwrap();

    assert_eq!(
        (catalog.total, result.total_hits),
        (COUNT, COUNT),
        "reopened catalog rows and body search hits must cover every acknowledged import"
    );
    let ids: BTreeSet<_> = report
        .imported
        .into_iter()
        .map(|file| file.document_id)
        .collect();
    let catalog_ids: BTreeSet<_> = catalog.documents.into_iter().map(|row| row.id).collect();
    let hit_ids: BTreeSet<_> = result.hits.into_iter().map(|hit| hit.document_id).collect();
    assert_eq!(catalog_ids, ids);
    assert_eq!(hit_ids, ids);
}

#[tokio::test(flavor = "multi_thread")]
async fn unavailable_index_writer_does_not_fail_storage_mutations() {
    let (temp, state, mut events) = app().await;
    let ns = collection(&state, "Unavailable search writer").await;
    let path = temp.path().join("note.txt");
    std::fs::write(&path, b"still readable without search").unwrap();
    state.index_worker.shutdown().await.unwrap();

    let report = timeout(WAIT, state.pipeline.import_files(ns, vec![path]))
        .await
        .expect("the import should settle even if the index is unavailable");
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    assert_eq!(report.imported.len(), 1);
    let id = &report.imported[0].document_id;
    let stored = state
        .research()
        .extraction(ns, id, None, &[])
        .await
        .unwrap();
    assert!(stored.markdown.contains("still readable without search"));
    let collection = ns.to_string();
    let progress = wait_for_idle(&mut events, &collection).await;
    assert_eq!(progress.listing_revision, 0, "the catalog commit failed");
    let import = progress.import.unwrap();
    assert!(!import.active);
    assert_eq!((import.done, import.total), (1, 1));
    assert_eq!(import.failed_to_import, 0);
    assert!(state
        .pipeline
        .get_import_failures(&collection)
        .await
        .is_empty());
    assert!(search::indexed_document_ids(&state.search, &collection)
        .unwrap()
        .is_empty());

    state.pipeline.trash_document(ns, id).await.unwrap();
    let trashed = state.research().document(ns, id).await.unwrap().unwrap();
    assert!(!trashed.is_active());
    let error = state.pipeline.trash_document(ns, id).await.unwrap_err();
    assert!(
        error.to_string().contains("not an active member"),
        "{error}"
    );

    state.pipeline.restore_document(ns, id).await.unwrap();
    let restored = state.research().document(ns, id).await.unwrap().unwrap();
    assert!(restored.is_active());
    let error = state.pipeline.restore_document(ns, id).await.unwrap_err();
    assert!(error.to_string().contains("not trashed"), "{error}");
    let evidence = state
        .research()
        .extraction(ns, id, None, &[])
        .await
        .unwrap();
    assert_eq!(evidence.revision, stored.revision);

    let report = state
        .pipeline
        .trash_documents(ns, vec![id.clone()])
        .await
        .unwrap();
    assert_eq!((report.completed, report.skipped, report.failed), (1, 0, 0));
    assert!(!state
        .research()
        .document(ns, id)
        .await
        .unwrap()
        .unwrap()
        .is_active());
    state.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn restoring_a_catalog_only_row_queues_its_retained_evidence() {
    let (temp, state, mut events) = app().await;
    let ns = collection(&state, "Retained evidence").await;
    let path = temp.path().join("note.txt");
    std::fs::write(&path, b"retained evidence").unwrap();
    let report = state.pipeline.import_files(ns, vec![path]).await;
    let id = &report.imported[0].document_id;
    let collection = ns.to_string();
    wait_for_idle(&mut events, &collection).await;

    state.pipeline.trash_document(ns, id).await.unwrap();
    // Rebuilding lists trashed members but does not index their evidence.
    state.rebuild_search_index().await.unwrap();
    let external_id = search::document_external_id(&collection, id);
    assert!(
        search::get_indexed_document_by_external_id(&state.search, &external_id)
            .unwrap()
            .is_none()
    );

    state.pipeline.restore_document(ns, id).await.unwrap();
    let page = search::catalog_window(&state.search, &collection, false, "", 0, 10, None).unwrap();
    assert_eq!(page.total, 1);
    assert_eq!(&page.documents[0].id, id);

    wait_for_idle(&mut events, &collection).await;
    let result = state.research().search(ns, "evidence", 10).await.unwrap();
    assert_eq!(result.total_hits, 1);
    assert_eq!(&result.hits[0].document_id, id);
    state.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn deleting_a_collection_cancels_the_pending_import_and_removes_search_records() {
    let (temp, state, mut events) = app().await;
    let ns = collection(&state, "Delete during import").await;
    let collection = ns.to_string();
    let existing = temp.path().join("existing.txt");
    let pending = temp.path().join("pending.txt");
    std::fs::write(&existing, b"existing evidence").unwrap();
    std::fs::write(&pending, b"different evidence").unwrap();
    let report = state.pipeline.import_files(ns, vec![existing]).await;
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    assert_eq!(report.imported.len(), 1);
    let previous = wait_for_idle(&mut events, &collection).await;
    let indexed = search::indexed_document_ids(&state.search, &collection).unwrap();
    assert_eq!(indexed.len(), 1);
    assert!(indexed.contains(&report.imported[0].document_id));

    let storage_gate = state.storage.write().await;
    let request = tokio::spawn({
        let pipeline = state.pipeline.clone();
        let pending = pending.clone();
        async move { pipeline.import_files(ns, vec![pending]).await }
    });
    wait_for_pending_import(&mut events, &collection, 1, previous.revision).await;
    let deletion = tokio::spawn({
        let state = state.clone();
        async move { state.delete_collection(ns).await }
    });
    // Deletion can only remove the collection after the gate is released.
    // The request must settle by cancellation, not by reading missing storage.
    let report = timeout(WAIT, request)
        .await
        .expect("deletion must cancel the pending import")
        .unwrap();
    assert!(report.imported.is_empty());
    assert_eq!(report.failed.len(), 1);
    assert_eq!(report.failed[0].path, pending);
    assert!(report.failed[0].message.contains("cancelled"));
    drop(storage_gate);
    timeout(WAIT, deletion)
        .await
        .expect("deletion must finish after cancellation")
        .unwrap()
        .unwrap();

    assert!(!state
        .storage
        .read()
        .await
        .collection_exists(ns)
        .await
        .unwrap());
    assert!(search::indexed_document_ids(&state.search, &collection)
        .unwrap()
        .is_empty());
    state.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rebuild_allows_imports_and_settles_before_collection_deletion() {
    let (temp, state, _events) = app().await;
    let ns = collection(&state, "Import during rebuild").await;
    let path = temp.path().join("note.txt");
    std::fs::write(&path, b"published during rebuild").unwrap();

    let blocker = BlockedWriter::hold(&state).await;

    // Start the rebuild while no background index work is queued. It cannot
    // complete while LMDB's writer is held, but the import can still finish.
    let rebuild = state.rebuild_search_index();
    tokio::pin!(rebuild);
    assert!(futures::poll!(&mut rebuild).is_pending());
    let report = timeout(WAIT, state.pipeline.import_files(ns, vec![path]))
        .await
        .expect("an import must be able to publish during a rebuild");
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    let id = &report.imported[0].document_id;
    assert!(state.research().extraction(ns, id, None, &[]).await.is_ok());

    let delete = state.delete_collection(ns);
    tokio::pin!(delete);
    assert!(futures::poll!(&mut delete).is_pending());
    blocker.release().await;
    let (rebuilt, deleted) = timeout(WAIT, async { tokio::join!(rebuild, delete) })
        .await
        .expect("the rebuild and deletion must both settle");
    rebuilt.unwrap();
    deleted.unwrap();
    assert!(!state
        .storage
        .read()
        .await
        .collection_exists(ns)
        .await
        .unwrap());
    assert!(search::indexed_document_ids(&state.search, &ns.to_string())
        .unwrap()
        .is_empty());
    state.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rebuild_reports_repopulation_failure_without_losing_evidence() {
    let (temp, state, mut events) = app().await;
    let ns = collection(&state, "Writer failure during rebuild").await;
    let path = temp.path().join("note.txt");
    std::fs::write(&path, b"retained evidence").unwrap();
    let report = state.pipeline.import_files(ns, vec![path]).await;
    let id = &report.imported[0].document_id;
    let collection = ns.to_string();
    wait_for_idle(&mut events, &collection).await;
    assert!(search::indexed_document_ids(&state.search, &collection)
        .unwrap()
        .contains(id));

    // Let clear commit, but block the collection reads for repopulation until
    // the real index writer has been taken offline.
    let storage = state.storage.write().await;
    let rebuild = state.rebuild_search_index();
    tokio::pin!(rebuild);
    timeout(WAIT, async {
        tokio::select! {
            result = &mut rebuild => panic!("rebuild settled before repopulation: {result:?}"),
            () = async {
                while !search::indexed_document_ids(&state.search, &collection).unwrap().is_empty() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            } => {}
        }
    })
    .await
    .expect("the index clear must commit");
    state.index_worker.shutdown().await.unwrap();
    drop(storage);

    let error = timeout(WAIT, rebuild).await.unwrap().unwrap_err();
    assert!(
        error
            .to_string()
            .contains("failed to repopulate search index"),
        "{error:#}"
    );
    let stored = state
        .research()
        .extraction(ns, id, None, &[])
        .await
        .unwrap();
    assert!(stored.markdown.contains("retained evidence"));
    state.shutdown().await.unwrap();
}
