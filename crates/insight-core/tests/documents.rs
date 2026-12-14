//! Collection documents: import, duplicates, originals, figures, trash and
//! restore, and what a reader is told about blank, partial and unreadable
//! documents.
//!
//! Everything here goes through public app, storage, research and catalog
//! operations and asserts what a caller observes: per-file import outcomes,
//! original bytes, evidence a citation resolves to, and listing statuses.
//! The fixtures are real Xberg inputs, so the expectations are what the pinned
//! extractor produces rather than a mocked answer.

mod xberg_support;

use insight_core::research::ResearchError;
use insight_core::storage::{Membership, ResultState};
use insight_core::MembershipView;
use xberg_support::{text_extraction, App, BLANK_PDF, NOTE_TXT, TEXT_PDF, UNICODE_PDF, WAIT};

/// A trashed document is still recorded, so a duplicate import of its bytes
/// reports the existing member without renaming it or restoring it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn original_identity_survives_renames_trash_and_duplicates() {
    let app = App::new().await;
    let namespace = app.collection("Documents").await;

    let first = app.path("first-name.pdf", TEXT_PDF);
    let report = app.import(namespace, vec![first]).await;
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    assert_eq!(report.imported.len(), 1);
    assert!(!report.imported[0].duplicate);
    let document_id = report.imported[0].document_id.clone();
    let ready = app.wait_for_ready(namespace, &document_id).await;

    // The original is byte-identical to what was imported.
    assert_eq!(
        app.original(namespace, &document_id).await,
        Some(TEXT_PDF.to_vec())
    );

    // The same bytes under another name are the same member.
    let second = app.path("second-name.pdf", TEXT_PDF);
    let report = app.import(namespace, vec![second]).await;
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    assert_eq!(report.imported.len(), 1);
    assert!(
        report.imported[0].duplicate,
        "identical bytes are one member"
    );
    assert_eq!(report.imported[0].document_id, document_id);

    app.wait_for_pipeline_idle(namespace).await;
    let page = app.documents(namespace, false, 0, 10);
    assert_eq!(page.total, 1);
    assert_eq!(page.documents[0].name.as_deref(), Some("first-name.pdf"));
    assert!(page.documents[0].is_active());

    // Trash it, then import the same bytes under a third name.
    app.state
        .pipeline
        .trash_document(namespace, &document_id)
        .await
        .unwrap();

    let third = app.path("third-name.pdf", TEXT_PDF);
    let report = app.import(namespace, vec![third]).await;
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    assert!(report.imported[0].duplicate);
    assert_eq!(report.imported[0].document_id, document_id);

    let head = app.head(namespace, &document_id).await;
    assert!(
        !head.is_active(),
        "a duplicate import does not restore a trashed document"
    );
    assert_eq!(head.result, ready, "and does not replace its result");
    let record = head.record.expect("membership is local");
    assert_eq!(record.name, "first-name.pdf", "and does not rename it");
    assert!(matches!(record.membership, Membership::Trashed { .. }));

    let all = app.documents(namespace, true, 0, 10);
    assert_eq!(all.total, 1);
    assert_eq!(all.documents[0].name.as_deref(), Some("first-name.pdf"));
    assert!(matches!(
        all.documents[0].membership,
        Some(MembershipView::Trashed { .. })
    ));
    assert!(
        app.original(namespace, &document_id).await.is_none(),
        "a trashed document is not readable as an active original"
    );

    // Restore exposes the same evidence and the same original.
    app.state
        .pipeline
        .restore_document(namespace, &document_id)
        .await
        .unwrap();
    assert_eq!(app.head(namespace, &document_id).await.result, ready);
    assert_eq!(
        app.original(namespace, &document_id).await,
        Some(TEXT_PDF.to_vec())
    );
    app.stop().await;
}

/// The same original can be a member of two independent collections: each
/// records its own membership and result, and trashing one leaves the other
/// readable.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn same_original_in_two_collections_is_independent() {
    let app = App::new().await;
    let left = app.collection("Left").await;
    let right = app.collection("Right").await;
    let path = app.path("shared.pdf", TEXT_PDF);

    let left_report = app.import(left, vec![path.clone()]).await;
    let right_report = app.import(right, vec![path]).await;
    assert!(left_report.failed.is_empty(), "{:?}", left_report.failed);
    assert!(right_report.failed.is_empty(), "{:?}", right_report.failed);
    assert!(!left_report.imported[0].duplicate);
    assert!(
        !right_report.imported[0].duplicate,
        "a different collection records its own membership"
    );
    let document_id = left_report.imported[0].document_id.clone();
    assert_eq!(right_report.imported[0].document_id, document_id);

    app.wait_for_ready(left, &document_id).await;
    app.wait_for_ready(right, &document_id).await;

    let expected = "This is a test document with enough characters to count as digital\n";
    for namespace in [left, right] {
        app.wait_for_pipeline_idle(namespace).await;
        let page = app.documents(namespace, false, 0, 10);
        assert_eq!(page.total, 1);
        assert_eq!(page.documents[0].id, document_id);
        let passage = app
            .research()
            .read(namespace, &document_id, None, 0, usize::MAX)
            .await
            .unwrap();
        assert_eq!(passage.text(), expected);
    }

    app.state
        .pipeline
        .trash_document(left, &document_id)
        .await
        .unwrap();

    assert_eq!(app.documents(left, false, 0, 10).total, 0);
    assert_eq!(app.documents(right, false, 0, 10).total, 1);
    assert!(app.original(left, &document_id).await.is_none());
    assert_eq!(
        app.original(right, &document_id).await,
        Some(TEXT_PDF.to_vec())
    );
    assert!(matches!(
        app.research().read(left, &document_id, None, 0, 100).await,
        Err(ResearchError::NotFound { .. })
    ));
    assert_eq!(
        app.research()
            .read(right, &document_id, None, 0, usize::MAX)
            .await
            .unwrap()
            .text(),
        expected
    );

    app.state
        .pipeline
        .restore_document(left, &document_id)
        .await
        .unwrap();
    assert_eq!(app.documents(left, false, 0, 10).total, 1);
    app.stop().await;
}

/// A plain text import remains readable.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn plain_text_is_readable() {
    let app = App::new().await;
    let namespace = app.collection("Notes").await;
    let document_id = app.import_ready(namespace, "note.txt", NOTE_TXT).await;

    let extraction = app.extraction(namespace, &document_id).await;
    assert_eq!(extraction.name, "note.txt");
    assert_eq!(
        app.full_text(namespace, &document_id).await,
        "first line of the note second line of the note\n"
    );

    app.stop().await;
}

/// A file the extractor cannot read is a local import failure: nothing is
/// accepted, so it never becomes a member the reader has to be told about.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unreadable_file_is_not_imported() {
    let app = App::new().await;
    let namespace = app.collection("Failures").await;

    let report = app
        .import(
            namespace,
            vec![app.path("broken.pdf", b"this is not a document")],
        )
        .await;
    assert!(report.imported.is_empty(), "{:?}", report.imported);
    assert_eq!(report.failed.len(), 1, "{:?}", report.failed);
    let heads = app
        .state
        .storage
        .read()
        .await
        .document_heads(namespace)
        .await
        .unwrap();
    assert!(
        heads.is_empty(),
        "a failed import leaves no membership behind"
    );
    assert!(app.search(namespace, "document", 10).await.hits.is_empty());
    app.stop().await;
}

/// A blank extraction is published and readable as empty evidence.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_blank_document_is_readable() {
    let app = App::new().await;
    let namespace = app.collection("Outcomes").await;
    let blank = app.import_ready(namespace, "blank.pdf", BLANK_PDF).await;

    let extraction = app.extraction(namespace, &blank).await;
    assert_eq!(extraction.markdown, "", "no text was invented");
    let passage = app
        .research()
        .read(namespace, &blank, None, 0, 1_000)
        .await
        .unwrap();
    assert_eq!(passage.text(), "");
    app.stop().await;
}

/// An image reference in canonical Markdown corresponds to a servable figure.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn canonical_image_reference_resolves_to_a_figure() {
    let app = App::new().await;
    let namespace = app.collection("Figures").await;
    let unicode = app
        .import_ready(namespace, "unicode.pdf", UNICODE_PDF)
        .await;

    let markdown = app.full_text(namespace, &unicode).await;
    assert!(markdown.contains("![](image_0.jpeg)"));
    let extraction = app.extraction(namespace, &unicode).await;
    assert_eq!(extraction.figures[0].occurrence, 0);
    assert_eq!(extraction.figures[0].mime, "image/jpeg");
    let figure = app
        .research()
        .figure(namespace, &unicode, &extraction.revision, 0)
        .await
        .unwrap();
    assert!(!figure.bytes.is_empty());
    app.stop().await;
}

/// Trashing hides a document immediately and restoring exposes the very same
/// evidence without extracting anything.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn trash_and_restore_expose_the_same_evidence_without_extraction() {
    let app = App::new().await;
    let namespace = app.collection("Reversible").await;
    let document_id = app.import_ready(namespace, "note.txt", NOTE_TXT).await;

    // Known evidence: an extraction would replace it with the real note text,
    // so the exact bytes prove that trash and restore never extract.
    let revision = app
        .commit_text(namespace, &document_id, "evidence that must survive trash")
        .await;
    app.wait_for_hits(namespace, "survive", 1).await;

    app.state
        .pipeline
        .trash_document(namespace, &document_id)
        .await
        .unwrap();

    assert_eq!(app.documents(namespace, false, 0, 10).total, 0);
    let all = app.documents(namespace, true, 0, 10);
    assert_eq!(all.total, 1);
    assert!(matches!(
        all.documents[0].membership,
        Some(MembershipView::Trashed { .. })
    ));
    assert!(matches!(
        app.research()
            .read(namespace, &document_id, None, 0, 100)
            .await,
        Err(ResearchError::NotFound { .. })
    ));
    assert!(app.original(namespace, &document_id).await.is_none());
    // Even a local index record that still holds the old evidence cannot
    // disclose a trashed document.
    assert!(app.search(namespace, "survive", 10).await.hits.is_empty());

    app.state
        .pipeline
        .restore_document(namespace, &document_id)
        .await
        .unwrap();

    let head = app.head(namespace, &document_id).await;
    assert!(head.is_active());
    assert_eq!(head.revision(), Some(revision.as_str()));
    let passage = app
        .research()
        .read(namespace, &document_id, Some(&revision), 0, usize::MAX)
        .await
        .unwrap();
    assert_eq!(passage.text(), "evidence that must survive trash");
    assert_eq!(
        app.original(namespace, &document_id).await,
        Some(NOTE_TXT.to_vec())
    );

    app.wait_for_hits(namespace, "survive", 1).await;
    app.stop().await;
}

/// `include_trashed` means *all* members, not only trashed ones.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn listing_can_include_all_members_not_only_trashed_ones() {
    let app = App::new().await;
    let namespace = app.collection("Members").await;

    let active = app.import_ready(namespace, "active.txt", NOTE_TXT).await;
    let trashed = app
        .import_ready(namespace, "trashed.txt", b"another note to be trashed")
        .await;
    app.wait_for_pipeline_idle(namespace).await;
    app.state
        .pipeline
        .trash_document(namespace, &trashed)
        .await
        .unwrap();

    let active_only = app.documents(namespace, false, 0, 10);
    assert_eq!(active_only.total, 1);
    assert_eq!(active_only.documents[0].id, active);

    let all = app.documents(namespace, true, 0, 10);
    assert_eq!(all.total, 2, "all members, active and trashed");
    let ids: Vec<&str> = all
        .documents
        .iter()
        .map(|summary| summary.id.as_str())
        .collect();
    assert!(ids.contains(&active.as_str()));
    assert!(ids.contains(&trashed.as_str()));
    let active_summary = all
        .documents
        .iter()
        .find(|summary| summary.id == active)
        .unwrap();
    assert!(matches!(
        active_summary.membership,
        Some(MembershipView::Active)
    ));
    let trashed_summary = all
        .documents
        .iter()
        .find(|summary| summary.id == trashed)
        .unwrap();
    assert!(matches!(
        trashed_summary.membership,
        Some(MembershipView::Trashed { .. })
    ));
    app.stop().await;
}

/// An unavailable file is reported without rejecting the rest of the batch.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_missing_file_does_not_discard_the_batch() {
    let app = App::new().await;
    let namespace = app.collection("Batch import").await;
    let missing = app.data_dir().join("missing.pdf");
    let good = app.path("good.txt", NOTE_TXT);

    let report = app.import(namespace, vec![missing.clone(), good]).await;
    assert_eq!(report.imported.len(), 1, "the good file is still imported");
    assert_eq!(report.failed.len(), 1);
    assert_eq!(report.failed[0].path, missing);

    let document_id = &report.imported[0].document_id;
    app.wait_for_ready(namespace, document_id).await;
    let heads = app
        .state
        .storage
        .read()
        .await
        .document_heads(namespace)
        .await
        .unwrap();
    assert!(
        matches!(heads.as_slice(), [head] if head.id == *document_id),
        "only the good file became a member: {heads:?}"
    );
    app.wait_for_pipeline_idle(namespace).await;
    let all = app.documents(namespace, true, 0, 10);
    assert_eq!(all.total, 1);
    assert_eq!(all.documents[0].name.as_deref(), Some("good.txt"));
    app.stop().await;
}

// =============================================================================
// Restart recovery in one process
// =============================================================================

/// An app can be shut down twice and still have its directory reopened.
///
/// Shutdown is the desktop app's exit path, so it has to be safe to reach more
/// than once, and it has to leave nothing behind that stops the next start.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_shutdown_can_be_repeated_and_the_directory_reopens() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");

    let app = App::at(&data).await;
    let namespace = app.collection("Repeatable").await;
    app.state.shutdown().await.unwrap();
    app.state.shutdown().await.unwrap();
    drop(app);

    let reopened = App::at(&data).await;
    assert!(reopened
        .state
        .storage
        .read()
        .await
        .collection_exists(namespace)
        .await
        .unwrap());
    reopened.stop().await;
}

/// A selection already in flight can hand off its indexing job after quit starts.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_indexes_a_selection_that_finishes_during_quit() {
    let temp = tempfile::tempdir().unwrap();
    let app = App::at(temp.path()).await;
    let ns = app.collection("Selections").await;
    let id = app.import_file(ns, "note.txt", NOTE_TXT).await;
    app.wait_for_hits(ns, "first", 1).await;
    let revision = app
        .state
        .storage
        .read()
        .await
        .publish_extraction(ns, &id, text_extraction("replacement evidence"))
        .await
        .unwrap();

    tokio::time::timeout(WAIT, async {
        let gate = app.state.storage.write().await;
        let select = app.state.pipeline.select_extraction(ns, &id, &revision);
        let shutdown = app.state.shutdown();
        tokio::pin!(select, shutdown);
        assert!(futures::poll!(&mut select).is_pending());
        assert!(futures::poll!(&mut shutdown).is_pending());
        drop(gate);
        tokio::try_join!(select, shutdown)
    })
    .await
    .expect("selection and shutdown must settle")
    .unwrap();
    drop(app);

    let reopened = App::at(temp.path()).await;
    // Inspect the persisted projection before startup verification can repair it.
    let results = insight_core::search::search_index(
        reopened.state.index_worker.index().unwrap(),
        insight_core::search::SearchParams {
            query: "replacement",
            collection_id: &ns.to_string(),
            offset: 0,
            limit: 1,
        },
    )
    .unwrap();
    assert_eq!(results.hits.len(), 1);
    assert_eq!(results.hits[0].result_revision, revision);
    reopened.stop().await;
}

/// Concurrent shutdown calls all return only after the one doing the work has
/// flushed the stores, so the directory reopens immediately afterwards.
///
/// This is the desktop app's exit path: the exit callback can race a second
/// exit request, and neither may close the stores while the other is still
/// joining the app's tasks.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_shutdowns_all_wait_for_the_same_durable_shutdown() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");

    let app = App::at(&data).await;
    let namespace = app.collection("Concurrent shutdown").await;
    let document_id = app.import_ready(namespace, "text.pdf", TEXT_PDF).await;

    let state = app.state.clone();
    let (first, second) = tokio::join!(state.shutdown(), state.shutdown());
    first.unwrap();
    second.unwrap();
    drop(state);
    drop(app);

    let reopened = App::at(&data).await;
    let head = reopened.head(namespace, &document_id).await;
    assert!(head.is_active(), "membership survived the concurrent stop");
    assert!(
        matches!(head.result, ResultState::Ready { .. }),
        "the published extraction survived the concurrent stop: {:?}",
        head.result
    );
    assert_eq!(
        reopened.original(namespace, &document_id).await,
        Some(TEXT_PDF.to_vec()),
        "the accepted original is flushed before every shutdown caller returns"
    );
    assert_eq!(
        reopened.full_text(namespace, &document_id).await,
        "This is a test document with enough characters to count as digital\n"
    );
    reopened.stop().await;
}
