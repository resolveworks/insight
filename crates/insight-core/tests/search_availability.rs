//! Startup requires a local index. Later failures are isolated to affected projections.

mod xberg_support;

use std::time::Duration;

use insight_core::pipeline::SearchState;
use insight_core::storage::{doc_key, DocumentRecord, Membership};
use insight_core::{AppState, SearchIndexOpenError};
use iroh_docs::NamespaceId;
use tokio::time::{sleep, Instant};
use xberg_support::{App, NOTE_TXT, WAIT};

async fn wait_for_coverage(app: &App, namespace: NamespaceId, state: SearchState) {
    let collection = namespace.to_string();
    let deadline = Instant::now() + WAIT;
    loop {
        let progress = app.state.pipeline.get_progress(&collection).await;
        if progress.as_ref().is_some_and(|p| {
            !p.is_active() && p.search.catalog == state && p.search.evidence == state
        }) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "expected {state:?} coverage for {namespace}, got {progress:?}"
        );
        sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test]
async fn blocked_index_stops_startup_and_a_fresh_start_recovers_stored_evidence() {
    let temp = tempfile::tempdir().unwrap();
    let app = App::at(temp.path()).await;
    let config = app.config.clone();
    let notes = app.collection("Notes").await;
    let id = app.import_file(notes, "note.txt", NOTE_TXT).await;
    let revision = app.commit_text(notes, &id, "Peregrine evidence").await;
    app.stop().await;

    // A non-directory is an access problem, not a damaged index we can replace.
    std::fs::remove_dir_all(&config.search_dir).unwrap();
    std::fs::write(&config.search_dir, b"not an index").unwrap();
    let error = AppState::new(config.clone())
        .await
        .err()
        .expect("startup must fail");
    assert!(error.is::<SearchIndexOpenError>(), "{error:#}");
    assert_eq!(std::fs::read(&config.search_dir).unwrap(), b"not an index");

    std::fs::remove_file(&config.search_dir).unwrap();
    let app = App::at(temp.path()).await;
    app.state.restore_configs_from_settings().await.unwrap();
    wait_for_coverage(&app, notes, SearchState::Ready).await;
    let result = app.search(notes, "peregrine", 10).await;
    assert!(
        matches!(result.hits.as_slice(), [hit] if hit.document_id == id && hit.revision == revision)
    );
    assert_eq!(app.original(notes, &id).await.as_deref(), Some(NOTE_TXT));
    app.stop().await;
}

async fn write_membership(app: &App, namespace: NamespaceId, id: &str, body: Vec<u8>) {
    let storage = &app.state.storage;
    let doc = storage.docs().open(namespace).await.unwrap().unwrap();
    doc.set_bytes(
        storage.docs().author_default().await.unwrap(),
        doc_key(id),
        body,
    )
    .await
    .unwrap();
    doc.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn malformed_membership_is_isolated_and_live_correction_restores_coverage() {
    let app = App::new().await;
    let left = app.collection("Left").await;
    let right = app.collection("Right").await;
    for namespace in [left, right] {
        app.state.watch_namespace(namespace).await.unwrap();
    }
    let left_id = app
        .import_file(left, "left.txt", b"canary on the left")
        .await;
    let right_id = app
        .import_file(right, "right.txt", b"canary on the right")
        .await;
    for namespace in [left, right] {
        app.wait_for_hits(namespace, "canary", 1).await;
        wait_for_coverage(&app, namespace, SearchState::Ready).await;
    }

    let broken = app.import_file(left, "before.txt", b"obsolete text").await;
    app.wait_for_hits(left, "obsolete", 1).await;
    write_membership(&app, left, &broken, b"not valid JSON".to_vec()).await;
    wait_for_coverage(&app, left, SearchState::Incomplete).await;

    // A failed update leaves the last indexed version visible with a warning.
    let stale = app.search(left, "obsolete", 10).await;
    assert_eq!(stale.coverage.evidence, SearchState::Incomplete);
    assert!(matches!(stale.hits.as_slice(), [hit] if hit.document_id == broken));

    let found = app
        .research()
        .find(left, &broken, None, "obsolete", 0)
        .await
        .unwrap();
    assert_eq!(found.coverage.evidence, SearchState::Incomplete);
    assert_eq!(found.passages.len(), 1);

    // Healthy evidence can still be updated in the affected collection.
    app.commit_text(left, &left_id, "Updated canary evidence")
        .await;
    app.wait_for_hits(left, "updated", 1).await;
    wait_for_coverage(&app, left, SearchState::Incomplete).await;
    for (namespace, id, state, total) in [
        (left, &left_id, SearchState::Incomplete, 2),
        (right, &right_id, SearchState::Ready, 1),
    ] {
        let results = app.search(namespace, "canary", 10).await;
        assert_eq!(results.coverage.evidence, state);
        assert!(matches!(results.hits.as_slice(), [hit] if &hit.document_id == id));
        let page = app.research().documents(namespace, 10).await.unwrap();
        assert_eq!(page.coverage.catalog, state);
        assert_eq!(page.total, total);
        assert!(page.documents.iter().any(|row| &row.id == id));
    }

    let record = DocumentRecord {
        name: "corrected.txt".into(),
        imported_by: app.state.storage.docs().author_default().await.unwrap(),
        imported_at: "2026-01-01T00:00:00Z".into(),
        membership: Membership::Active,
    };
    write_membership(&app, left, &broken, serde_json::to_vec(&record).unwrap()).await;
    wait_for_coverage(&app, left, SearchState::Ready).await;
    let page = app.research().documents(left, 10).await.unwrap();
    assert_eq!(page.total, 2);
    assert_eq!(
        app.search(left, "obsolete", 10).await.hits[0].document_id,
        broken
    );
    assert!(page.documents.iter().any(|row| row.id == left_id));
    assert!(page
        .documents
        .iter()
        .any(|row| { row.id == broken && row.name.as_deref() == Some("corrected.txt") }));
    app.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shared_selection_bytes_reconcile_a_waiting_collection_without_a_new_entry() {
    use insight_core::storage::{extraction_key, selection_key, SelectionRecord};
    use iroh_blobs::Hash;
    use xberg_support::text_extraction;

    let app = App::new().await;
    let left = app.collection("Waiting").await;
    let right = app.collection("Selecting").await;
    let id = app.import_file(left, "note.txt", NOTE_TXT).await;
    app.import_file(right, "note.txt", NOTE_TXT).await;
    app.wait_for_pipeline_idle(left).await;
    let root = {
        let storage = &app.state.storage;
        let root = storage
            .publish_extraction(right, &id, text_extraction("Kestrel evidence"))
            .await
            .unwrap();
        let doc = storage.docs().open(left).await.unwrap().unwrap();
        let author = storage.docs().author_default().await.unwrap();
        let len = storage.blob(&root).await.unwrap().unwrap().len();
        doc.set_hash(
            author,
            extraction_key(&id, &root),
            root.parse().unwrap(),
            len as u64,
        )
        .await
        .unwrap();
        // The peer sent the selection entry, but not its record body.
        let body = serde_json::to_vec(&SelectionRecord {
            root: root.clone(),
            mime: "text/plain".into(),
        })
        .unwrap();
        doc.set_hash(
            author,
            selection_key(&id),
            Hash::new(&body),
            body.len() as u64,
        )
        .await
        .unwrap();
        doc.close().await.unwrap();
        root
    };
    app.state.watch_namespace(left).await.unwrap();
    app.wait_for_pipeline_idle(left).await;
    let before = app.search(left, "note", 10).await;
    assert_eq!(before.total_hits, 0, "even a filename match needs evidence");
    assert_eq!(before.coverage.waiting, 1);
    let page = app.research().documents(left, 10).await.unwrap();
    assert!(
        matches!(page.documents.as_slice(), [item] if item.name.as_deref() == Some("note.txt"))
    );
    // Only the other collection publishes an entry. Its selection supplies
    // exactly the bytes missing from this device's shared blob store.
    app.state
        .pipeline
        .select_extraction(right, &id, &root)
        .await
        .unwrap();
    let found = app.wait_for_hits(left, "kestrel", 1).await;
    assert_eq!(found.hits[0].revision, root);
    wait_for_coverage(&app, left, SearchState::Ready).await;
    assert_eq!(app.search(left, "kestrel", 10).await.coverage.waiting, 0);
    app.stop().await;
}

#[tokio::test]
async fn unchanged_evidence_survives_restart_and_membership_edits_without_the_source() {
    use insight_core::storage::extraction_key_parts;
    use insight_core::ResearchError;
    use xberg_support::text_extraction;

    let temp = tempfile::tempdir().unwrap();
    let app = App::at(temp.path()).await;
    let ns = app.collection("Notes").await;
    let text = format!("Peregrine {}", "word ".repeat(66_000));
    let id = app
        .known_document(ns, "note.txt", NOTE_TXT, text_extraction(&text))
        .await;
    let revision = app.wait_for_hits(ns, "peregrine", 1).await.hits[0]
        .revision
        .clone();

    // Keep the replica and milli but drop the blobs. Matching entries must
    // suffice even without the membership and selection records' bytes.
    let storage = &app.state.storage;
    let mut records = Vec::new();
    for entry in storage.catalog_entries(ns).await.unwrap() {
        if extraction_key_parts(std::str::from_utf8(entry.key()).unwrap()).is_none() {
            records.push(storage.blobs.get_bytes(entry.content_hash()).await.unwrap());
        }
    }
    let blobs = app.config.iroh_dir.join("blobs");
    app.stop().await;
    std::fs::remove_dir_all(blobs).unwrap();
    let app = App::at(temp.path()).await;
    app.state.restore_configs_from_settings().await.unwrap();
    app.wait_for_pipeline_idle(ns).await;
    let results = app.search(ns, "peregrine", 10).await;
    assert_eq!(results.coverage.partial, 1);
    assert_eq!(results.coverage.waiting, 0);
    assert_eq!(results.hits[0].revision, revision);
    assert_eq!(
        app.documents(ns, false, 0, 10).documents[0].partially_indexed,
        Some(true)
    );

    // Restore only the records and original. A membership edit must reuse
    // the indexed text, while a direct read still reports missing evidence.
    for bytes in records {
        app.state.storage.blobs.add_slice(bytes).await.unwrap();
    }
    app.state.storage.blobs.add_slice(NOTE_TXT).await.unwrap();
    assert!(matches!(
        app.research().read(ns, &id, Some(&revision), 0, 100).await,
        Err(ResearchError::WaitingForContent { .. })
    ));
    app.state.pipeline.trash_document(ns, &id).await.unwrap();
    assert_eq!(app.search(ns, "peregrine", 10).await.total_hits, 0);
    app.state.pipeline.restore_document(ns, &id).await.unwrap();
    app.state.watch_namespace(ns).await.unwrap();
    app.wait_for_pipeline_idle(ns).await;
    let results = app.search(ns, "peregrine", 10).await;
    assert_eq!(results.coverage.evidence, SearchState::Ready);
    assert_eq!(results.coverage.partial, 1);
    assert_eq!(results.hits[0].revision, revision);
    app.stop().await;
}
