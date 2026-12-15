//! Collection documents: import, duplicates, originals, figures, trash and
//! restore, and what a reader is told about blank, partial and unreadable
//! documents.
//!
//! Everything here goes through public app, storage, research and catalog
//! operations and asserts what a caller observes: collection membership,
//! original bytes, evidence a citation resolves to, and listing statuses.
//! The fixtures are real Xberg inputs, so the expectations are what the pinned
//! extractor produces rather than a mocked answer.

mod xberg_support;

use insight_core::extraction::{ExtractedResource, ResourceMetadata};
use insight_core::research::ResearchError;
use insight_core::storage::{Membership, ResultState};
use insight_core::MembershipView;
use iroh_blobs::{hashseq::HashSeq, Hash};
use xberg_support::{text_extraction, App, BLANK_PDF, NOTE_TXT, TEXT_PDF, UNICODE_PDF, WAIT};

/// Importing the same bytes under a new name neither renames the existing
/// document nor restores it from the trash.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn original_identity_survives_renames_trash_and_duplicates() {
    let app = App::new().await;
    let namespace = app.collection("Documents").await;

    let document_id = app.import_file(namespace, "first-name.pdf", TEXT_PDF).await;
    let ready = app.head(namespace, &document_id).await.result;
    assert!(matches!(ready, ResultState::Ready { .. }));

    // The original is byte-identical to what was imported.
    assert_eq!(
        app.original(namespace, &document_id).await,
        Some(TEXT_PDF.to_vec())
    );

    // The same bytes under another name are the same member.
    app.import_file(namespace, "second-name.pdf", TEXT_PDF)
        .await;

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

    app.import_file(namespace, "third-name.pdf", TEXT_PDF).await;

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

    for namespace in [left, right] {
        app.state
            .pipeline
            .import_files(namespace, vec![path.clone()])
            .await
            .unwrap();
    }
    let document_id = iroh_blobs::Hash::new(TEXT_PDF).to_hex();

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
    let document_id = app.import_file(namespace, "note.txt", NOTE_TXT).await;

    let extraction = app.extraction(namespace, &document_id).await;
    assert_eq!(extraction.document.name, "note.txt");
    assert_eq!(
        app.full_text(namespace, &document_id).await,
        "first line of the note second line of the note\n"
    );

    app.stop().await;
}

/// A blank extraction is published and readable as empty evidence.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_blank_document_is_readable() {
    let app = App::new().await;
    let namespace = app.collection("Outcomes").await;
    let blank = app.import_file(namespace, "blank.pdf", BLANK_PDF).await;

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
    let unicode = app.import_file(namespace, "unicode.pdf", UNICODE_PDF).await;

    let markdown = app.full_text(namespace, &unicode).await;
    assert!(markdown.contains("![](image_0.jpeg)"));
    let extraction = app.extraction(namespace, &unicode).await;
    assert_eq!(extraction.figures[0].occurrence, 0);
    assert_eq!(extraction.figures[0].mime, "image/jpeg");
    let (revision, figure) = app
        .research()
        .figure(namespace, &unicode, None, 0)
        .await
        .unwrap();
    assert_eq!(revision, extraction.revision);
    assert!(!figure.bytes.is_empty());

    // A peer can resolve the published evidence without knowing Xberg's naming scheme.
    let storage = &app.state.storage;
    let root = storage.blob(&revision).await.unwrap().unwrap();
    let links = HashSeq::new(root.into()).unwrap();
    let metadata = storage
        .blob(&links.get(0).unwrap().to_hex())
        .await
        .unwrap()
        .unwrap();
    let metadata: serde_json::Value = serde_json::from_slice(&metadata).unwrap();
    assert_eq!(metadata["version"], 1);
    assert_eq!(metadata["parser"]["name"], "xberg");
    assert_eq!(links.get(1).unwrap().to_hex(), unicode);
    assert_eq!(links.get(2), Some(Hash::new(markdown.as_bytes())));
    let resource = &metadata["resources"][0];
    assert_eq!(resource["href"], "image_0.jpeg");
    assert_eq!(resource["role"], "figure");
    assert_eq!(resource["mime"], figure.mime);
    assert_eq!(links.get(3), Some(Hash::new(&figure.bytes)));
    app.stop().await;
}

/// The same bytes can occur twice with different links, and non-figure
/// resources must not shift the figure occurrences used in citations.
#[tokio::test]
async fn resource_links_survive_unfamiliar_parser_settings_and_repeated_blobs() {
    let app = App::new().await;
    let ns = app.collection("Resources").await;
    let mut run = text_extraction("![a](a.png) [note](note.txt) ![b](b.png)");
    run.parser.settings = serde_json::json!({"ocr": {"engine": "another-engine"}});
    let resource = |role: &str, mime: &str, href: &str, bytes: &[u8]| ExtractedResource {
        bytes: bytes.to_vec(),
        metadata: ResourceMetadata {
            role: role.into(),
            mime: mime.into(),
            href: href.into(),
        },
    };
    run.resources = vec![
        resource("figure", "image/png", "a.png", b"picture"),
        resource("attachment", "text/plain", "note.txt", b"note"),
        resource("figure", "image/png", "b.png", b"picture"),
    ];
    let id = app.known_document(ns, "source.txt", b"source", run).await;
    let storage = &app.state.storage;
    let head = app.head(ns, &id).await;
    let evidence = storage.evidence(ns, &head).await.unwrap().unwrap();
    let links: Vec<_> = evidence
        .resources
        .iter()
        .map(|r| (r.metadata.href.as_str(), r.blob))
        .collect();
    assert_eq!(
        links,
        [
            ("a.png", Hash::new(b"picture")),
            ("note.txt", Hash::new(b"note")),
            ("b.png", Hash::new(b"picture"))
        ]
    );
    let history = storage.extraction_history(ns, &id).await.unwrap();
    assert!(history[0].available);
    assert_eq!(history[0].ocr, None);
    let read = app.extraction(ns, &id).await;
    let figures: Vec<_> = read
        .figures
        .iter()
        .map(|f| (f.occurrence, f.href.as_str()))
        .collect();
    assert_eq!(figures, [(0, "a.png"), (1, "b.png")]);
    let (_, second) = app
        .research()
        .figure(ns, &id, Some(&read.revision), 1)
        .await
        .unwrap();
    assert_eq!(second.bytes, b"picture");
    app.stop().await;
}

/// Trashing hides a document immediately and restoring exposes the very same
/// evidence without extracting anything.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn trash_and_restore_expose_the_same_evidence_without_extraction() {
    let app = App::new().await;
    let namespace = app.collection("Reversible").await;
    let document_id = app.import_file(namespace, "note.txt", NOTE_TXT).await;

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

    let active = app.import_file(namespace, "active.txt", NOTE_TXT).await;
    let trashed = app
        .import_file(namespace, "trashed.txt", b"another note to be trashed")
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
        .collection_exists(namespace)
        .await
        .unwrap());
    reopened.stop().await;
}

/// A selection already in flight can hand off its indexing job after quit starts.
#[tokio::test]
async fn shutdown_indexes_a_selection_that_finishes_during_quit() {
    let temp = tempfile::tempdir().unwrap();
    let app = App::at(temp.path()).await;
    let ns = app.collection("Selections").await;
    let id = app.import_file(ns, "note.txt", NOTE_TXT).await;
    app.wait_for_hits(ns, "first", 1).await;
    let revision = app
        .state
        .storage
        .publish_extraction(ns, &id, text_extraction("replacement evidence"))
        .await
        .unwrap();

    tokio::time::timeout(WAIT, async {
        let select = app.state.pipeline.select_extraction(ns, &id, &revision);
        let shutdown = app.state.shutdown();
        tokio::pin!(select, shutdown);
        // Start quit while selection is waiting for its storage RPC. The
        // current-thread runtime cannot service that RPC between these polls.
        tokio::task::unconstrained(async {
            assert!(futures::poll!(&mut select).is_pending());
            assert!(futures::poll!(&mut shutdown).is_pending());
        })
        .await;
        tokio::try_join!(select, shutdown)
    })
    .await
    .expect("selection and shutdown must settle")
    .unwrap();
    drop(app);

    let reopened = App::at(temp.path()).await;
    // Inspect the persisted projection before startup verification can repair it.
    let results = insight_core::search::search_index(
        reopened.state.search_index.reader(),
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
    let document_id = app.import_file(namespace, "text.pdf", TEXT_PDF).await;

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
