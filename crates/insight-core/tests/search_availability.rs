//! Search failures leave authoritative storage and healthy projections usable.

mod xberg_support;

use std::{fs, time::Duration};

use insight_core::pipeline::SearchState;
use insight_core::research::DocumentStatus;
use insight_core::storage::{doc_key, DocumentRecord, Membership};
use insight_core::{runtime::create_conversation, ResearchError, BASE_SYSTEM_PROMPT};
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn blocked_search_leaves_storage_usable_and_recovers_on_restart() {
    let temp = tempfile::tempdir().unwrap();
    let search_path = temp.path().join("search");
    fs::write(&search_path, b"not a directory").unwrap();

    let app = App::at(temp.path()).await;
    let notes = app.collection("Notes").await;
    app.state.watch_namespace(notes).await.unwrap();
    let id = app.import_ready(notes, "note.txt", NOTE_TXT).await;
    // The parser cannot reproduce this selected extraction from the original.
    let text = "Peregrine evidence from a retained extraction.";
    let revision = app.commit_text(notes, &id, text).await;
    fs::remove_file(temp.path().join("note.txt")).unwrap();
    wait_for_coverage(&app, notes, SearchState::Unavailable).await;

    let research = app.research();
    assert!(matches!(
        research.documents(notes, 10).await,
        Err(ResearchError::SearchUnavailable)
    ));
    assert!(matches!(
        research.search(notes, "peregrine", 10).await,
        Err(ResearchError::SearchUnavailable)
    ));
    let summary = research.document(notes, &id).await.unwrap().unwrap();
    assert!(matches!(summary.status, DocumentStatus::Ready { .. }));
    assert_eq!(summary.partially_indexed, None);
    let passage = research
        .read(notes, &id, Some(&revision), 0, 100)
        .await
        .unwrap();
    assert_eq!(passage.text(), text);
    assert_eq!(app.original(notes, &id).await.as_deref(), Some(NOTE_TXT));
    let retained = app.extraction(notes, &id).await;
    assert_eq!(retained.revision, revision);
    assert_eq!(retained.markdown, text);
    assert_eq!(retained.partially_indexed, None);
    let conversation = create_conversation(&app.state, notes, "before", BASE_SYSTEM_PROMPT)
        .await
        .unwrap()
        .unwrap();
    assert!(conversation.collection_terms.is_none());
    app.stop().await;

    fs::remove_file(search_path).unwrap();
    let reopened = App::at(temp.path()).await;
    reopened
        .state
        .restore_configs_from_settings()
        .await
        .unwrap();
    wait_for_coverage(&reopened, notes, SearchState::Ready).await;
    let page = reopened.research().documents(notes, 10).await.unwrap();
    assert!(matches!(page.documents.as_slice(), [row] if row.id == id));
    let results = reopened.search(notes, "peregrine", 10).await;
    assert!(
        matches!(results.hits.as_slice(), [hit] if hit.document_id == id
        && hit.revision == revision && hit.quote.is_some())
    );
    // Recovery changes live search, not the context of existing conversations.
    let saved = reopened
        .state
        .memory
        .load_meta(&notes.to_string(), "before")
        .await
        .unwrap()
        .unwrap();
    assert!(saved.collection_terms.is_none());
    let fresh = create_conversation(&reopened.state, notes, "after", BASE_SYSTEM_PROMPT)
        .await
        .unwrap()
        .unwrap();
    assert!(fresh.collection_terms.unwrap().contains("peregrine"));
    reopened.stop().await;
}

async fn write_membership(app: &App, namespace: NamespaceId, id: &str, body: Vec<u8>) {
    let storage = &app.state.storage;
    let doc = storage.docs().open(namespace).await.unwrap().unwrap();
    doc.set_bytes(storage.author_id(), doc_key(id), body)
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
        .import_ready(left, "left.txt", b"canary on the left")
        .await;
    let right_id = app
        .import_ready(right, "right.txt", b"canary on the right")
        .await;
    for namespace in [left, right] {
        app.wait_for_hits(namespace, "canary", 1).await;
        wait_for_coverage(&app, namespace, SearchState::Ready).await;
    }

    let broken = iroh_blobs::Hash::new(b"original of the malformed member").to_hex();
    write_membership(&app, left, &broken, b"not valid JSON".to_vec()).await;
    wait_for_coverage(&app, left, SearchState::Incomplete).await;

    // Healthy evidence can still be updated in the affected collection.
    app.commit_text(left, &left_id, "Updated canary evidence")
        .await;
    app.wait_for_hits(left, "updated", 1).await;
    wait_for_coverage(&app, left, SearchState::Incomplete).await;
    for (namespace, id, state) in [
        (left, &left_id, SearchState::Incomplete),
        (right, &right_id, SearchState::Ready),
    ] {
        let results = app.search(namespace, "canary", 10).await;
        assert_eq!(results.coverage.evidence, state);
        assert!(matches!(results.hits.as_slice(), [hit] if &hit.document_id == id));
        let page = app.research().documents(namespace, 10).await.unwrap();
        assert_eq!(page.coverage.catalog, state);
        assert!(matches!(page.documents.as_slice(), [row] if &row.id == id));
    }

    let record = DocumentRecord {
        name: "corrected.txt".into(),
        imported_by: app.state.storage.author_id(),
        imported_at: "2026-01-01T00:00:00Z".into(),
        membership: Membership::Active,
    };
    write_membership(&app, left, &broken, serde_json::to_vec(&record).unwrap()).await;
    wait_for_coverage(&app, left, SearchState::Ready).await;
    let page = app.research().documents(left, 10).await.unwrap();
    assert_eq!(page.total, 2);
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
    let id = app.import_ready(left, "note.txt", NOTE_TXT).await;
    app.import_ready(right, "note.txt", NOTE_TXT).await;
    app.wait_for_pipeline_idle(left).await;
    let root = {
        let storage = &app.state.storage;
        let root = storage
            .publish_extraction(right, &id, text_extraction("Kestrel evidence"))
            .await
            .unwrap();
        let doc = storage.docs().open(left).await.unwrap().unwrap();
        let author = storage.author_id();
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
