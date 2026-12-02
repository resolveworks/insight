//! Collection documents: import, duplicates, originals, figures, trash and
//! restore, and what a reader is told about blank, corrupt and partial
//! documents.
//!
//! Everything here goes through the app's public operations — [`AppState`],
//! [`Storage`] and [`Research`] — and asserts what a caller observes: the
//! per-file import outcomes, the bytes of the original, the evidence a citation
//! resolves to, and the statuses a listing reports. The fixtures are real Xberg
//! inputs, so the expectations are what the pinned extractor produces rather
//! than a mocked answer.

mod xberg_support;

use insight_core::extraction::{FailureKind, Method, MAX_ORIGINAL_BYTES};
use insight_core::research::DocumentStatus;
use insight_core::storage::{CommitOutcome, Membership, ResultState};
use insight_core::{DocumentOutline, MembershipView, ResearchError};
use xberg_support::{App, BLANK_PDF, IMAGE_PNG, MIXED_PDF, NOTE_TXT, TEXT_PDF, UNICODE_PDF};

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

    let page = app.documents(namespace, false, 0, 10).await;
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

    let all = app.documents(namespace, true, 0, 10).await;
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

    let expected = "This is a test document with enough characters to count as digital";
    for namespace in [left, right] {
        let page = app.documents(namespace, false, 0, 10).await;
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

    assert_eq!(app.documents(left, false, 0, 10).await.total, 0);
    assert_eq!(app.documents(right, false, 0, 10).await.total, 1);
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
    assert_eq!(app.documents(left, false, 0, 10).await.total, 1);
    app.stop().await;
}

/// A plain text file has no page structure, so no page is invented for it and
/// its text is still citable by document and excerpt.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn plain_text_has_no_invented_page() {
    let app = App::new().await;
    let namespace = app.collection("Notes").await;
    let document_id = app.import_ready(namespace, "note.txt", NOTE_TXT).await;

    let outline = app.outline(namespace, &document_id).await;
    assert_eq!(outline.name, "note.txt");
    assert!(outline.units.is_none(), "a text file has no pages");
    assert!(outline.locations.is_empty(), "and no unit ranges");
    assert_eq!(
        app.full_text(namespace, &document_id).await,
        "first line of the note\nsecond line of the note"
    );

    let found = app
        .research()
        .find(namespace, &document_id, "second line", 5, 40)
        .await
        .unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].quote(), "second line");
    assert!(
        found[0].labels.is_empty(),
        "an unmapped passage is still citable, without a claimed page"
    );
    app.stop().await;
}

/// Membership is durable before extraction, so an accepted original can be
/// opened even when its extraction fails.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn accepted_original_stays_readable_when_extraction_fails() {
    let app = App::new().await;
    let namespace = app.collection("Failures").await;
    let broken = b"this is not a document".to_vec();

    let report = app
        .import(namespace, vec![app.path("broken.pdf", &broken)])
        .await;
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    let document_id = report.imported[0].document_id.clone();
    let ResultState::Failed { kind, message, .. } =
        app.wait_for_failure(namespace, &document_id).await
    else {
        unreachable!("wait_for_failure returned a failure")
    };
    assert_eq!(kind, FailureKind::Corrupt);
    assert!(!message.is_empty(), "the verdict names what went wrong");

    assert_eq!(
        app.original(namespace, &document_id).await,
        Some(broken),
        "the accepted original is still the document"
    );

    let page = app.documents(namespace, false, 0, 10).await;
    assert_eq!(page.total, 1);
    assert_eq!(page.documents[0].name.as_deref(), Some("broken.pdf"));
    assert!(matches!(
        page.documents[0].status,
        DocumentStatus::Failed {
            kind: FailureKind::Corrupt,
            ..
        }
    ));

    let summary = app
        .research()
        .document(namespace, &document_id)
        .await
        .unwrap()
        .expect("the document is recorded");
    assert!(matches!(
        summary.status,
        DocumentStatus::Failed {
            kind: FailureKind::Corrupt,
            ..
        }
    ));

    assert!(matches!(
        app.research()
            .read(namespace, &document_id, None, 0, 100)
            .await,
        Err(ResearchError::NotExtracted { .. })
    ));
    assert!(
        app.search(namespace, "document", 10).await.hits.is_empty(),
        "a failed document has no index record"
    );
    app.stop().await;
}

/// One batch holds a blank success, a corrupt failure and a mixed native/OCR
/// success; each file keeps its own outcome and the batch is not discarded.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn blank_corrupt_and_mixed_documents_keep_their_own_outcomes() {
    let app = App::new().await;
    let namespace = app.collection("Outcomes").await;

    let report = app
        .import(
            namespace,
            vec![
                app.path("blank.pdf", BLANK_PDF),
                app.path("broken.pdf", b"this is not a document"),
                app.path("mixed.pdf", MIXED_PDF),
            ],
        )
        .await;
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    assert_eq!(report.imported.len(), 3);
    let id_of = |name: &str| {
        report
            .imported
            .iter()
            .find(|import| import.path.file_name().unwrap() == name)
            .unwrap_or_else(|| panic!("{name} was not imported"))
            .document_id
            .clone()
    };
    let blank = id_of("blank.pdf");
    let broken = id_of("broken.pdf");
    let mixed = id_of("mixed.pdf");

    // A blank document is a successful extraction that invents no text.
    let ResultState::Ready { mime, units, .. } = app.wait_for_ready(namespace, &blank).await else {
        unreachable!()
    };
    assert_eq!(mime, "application/pdf");
    let outline = app.outline(namespace, &blank).await;
    assert_eq!(outline.text_bytes, 0, "no text was invented");
    assert_eq!(units.map(|units| units.total), Some(1), "the page counts");
    assert_eq!(
        outline.locations.len(),
        1,
        "the blank page keeps an empty range"
    );
    assert_eq!(outline.locations[0].start, 0);
    assert_eq!(outline.locations[0].end, 0);
    assert_eq!(
        outline.diagnostics.method,
        Some(Method::Ocr),
        "the pinned extractor reads the blank page with the OCR branch"
    );
    let passage = app
        .research()
        .read(namespace, &blank, None, 0, 1_000)
        .await
        .unwrap();
    assert_eq!(passage.text(), "");
    assert!(
        passage.labels.is_empty(),
        "an empty range covers no page, so no page is claimed"
    );

    // The corrupt file fails, visibly, with its original still openable.
    let ResultState::Failed { kind, .. } = app.wait_for_failure(namespace, &broken).await else {
        unreachable!()
    };
    assert_eq!(kind, FailureKind::Corrupt);
    assert_eq!(
        app.original(namespace, &broken).await,
        Some(b"this is not a document".to_vec())
    );

    // The mixed document keeps its native page and its OCR'd page apart.
    let ResultState::Ready { units, .. } = app.wait_for_ready(namespace, &mixed).await else {
        unreachable!()
    };
    let outline = app.outline(namespace, &mixed).await;
    assert_eq!(outline.diagnostics.method, Some(Method::Mixed));
    assert_eq!(units.map(|units| units.total), Some(2));
    assert_eq!(outline.locations.len(), 2);
    assert!(
        outline
            .diagnostics
            .warnings
            .iter()
            .any(|warning| warning.source == "ocr"),
        "the native page's OCR check warning survives with the text: {:?}",
        outline.diagnostics.warnings
    );
    let full = app.full_text(namespace, &mixed).await;
    for location in &outline.locations {
        assert_eq!(
            location.text(&full),
            &full[location.byte_range()],
            "each page's range selects its own text"
        );
    }
    assert_eq!(
        outline.locations[0].text(&full),
        "This is a test document with enough characters to count as digital",
        "page 1 is the native page"
    );
    assert!(
        outline.locations[1]
            .text(&full)
            .contains("scanned quarterly report"),
        "page 2 is the OCR'd page: {}",
        outline.locations[1].text(&full)
    );
    assert_eq!(outline.figures.len(), 1);
    assert_eq!(outline.figures[0].unit, Some(2));
    app.stop().await;
}

/// An image input keeps its real media type and comes back as the document's
/// own document-level figure; repeated images are ordered occurrences with
/// their own pages.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn images_and_repeated_figures_keep_real_mime_and_order() {
    let app = App::new().await;
    let namespace = app.collection("Figures").await;

    let report = app
        .import(
            namespace,
            vec![
                app.path("image.png", IMAGE_PNG),
                app.path("unicode.pdf", UNICODE_PDF),
            ],
        )
        .await;
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    let id_of = |name: &str| {
        report
            .imported
            .iter()
            .find(|import| import.path.file_name().unwrap() == name)
            .unwrap_or_else(|| panic!("{name} was not imported"))
            .document_id
            .clone()
    };
    let image = id_of("image.png");
    let unicode = id_of("unicode.pdf");

    // The PNG input is an image, not a page.
    let ResultState::Ready { mime, .. } = app.wait_for_ready(namespace, &image).await else {
        unreachable!()
    };
    assert_eq!(mime, "image/png");
    let outline = app.outline(namespace, &image).await;
    assert!(outline.units.is_none(), "an image is not a page");
    assert!(outline.locations.is_empty());
    assert_eq!(outline.figures.len(), 1);
    assert_eq!(outline.figures[0].occurrence, 0);
    assert_eq!(outline.figures[0].mime, "image/png");
    assert_eq!(
        outline.figures[0].unit, None,
        "an image input has no page to belong to"
    );
    let figure = app
        .research()
        .figure(namespace, &image, &outline.revision, 0)
        .await
        .unwrap();
    assert_eq!(figure.mime, "image/png");
    assert_eq!(
        figure.bytes, IMAGE_PNG,
        "the input image comes back as itself"
    );

    // The same JPEG drawn on pages 1 and 2 is two ordered occurrences.
    let ResultState::Ready { mime, units, .. } = app.wait_for_ready(namespace, &unicode).await
    else {
        unreachable!()
    };
    assert_eq!(mime, "application/pdf");
    assert_eq!(units.map(|units| units.total), Some(3));
    let outline = app.outline(namespace, &unicode).await;
    assert_eq!(outline.figures.len(), 2);
    assert_eq!(outline.figures[0].occurrence, 0);
    assert_eq!(outline.figures[0].unit, Some(1));
    assert_eq!(outline.figures[0].mime, "image/jpeg");
    assert_eq!(outline.figures[1].occurrence, 1);
    assert_eq!(outline.figures[1].unit, Some(2));
    assert_eq!(outline.figures[1].mime, "image/jpeg");

    let first = app
        .research()
        .figure(namespace, &unicode, &outline.revision, 0)
        .await
        .unwrap();
    let second = app
        .research()
        .figure(namespace, &unicode, &outline.revision, 1)
        .await
        .unwrap();
    assert_eq!(
        first.bytes, second.bytes,
        "both occurrences carry the same encoded bytes"
    );
    assert!(
        first.bytes.starts_with(&[0xff, 0xd8, 0xff]),
        "JPEG container"
    );
    assert!(
        UNICODE_PDF
            .windows(first.bytes.len())
            .any(|window| window == first.bytes),
        "the figure is the source's encoded image, not a re-encode"
    );
    assert!(
        app.research()
            .figure(namespace, &unicode, &outline.revision, 2)
            .await
            .is_err(),
        "an occurrence past the end is not served"
    );

    // A passage on page 3 carries no figure handle: the images are on pages 1
    // and 2.
    let page_three = outline.locations[2].byte_range();
    let page_three_passage = app
        .research()
        .read(namespace, &unicode, None, page_three.start, 200)
        .await
        .unwrap();
    assert!(page_three_passage
        .labels
        .iter()
        .any(|label| label.number == 3));
    assert!(
        page_three_passage.figures.is_empty(),
        "a page without an image has no figure handle"
    );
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
    app.reindex(namespace).await;
    app.wait_for_hits(namespace, "survive", 1).await;

    app.state
        .pipeline
        .trash_document(namespace, &document_id)
        .await
        .unwrap();

    assert_eq!(app.documents(namespace, false, 0, 10).await.total, 0);
    let all = app.documents(namespace, true, 0, 10).await;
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

    // Neither explicit extraction action applies, so restore queued no work.
    let retry = app
        .state
        .pipeline
        .retry_extraction(namespace, &document_id)
        .await
        .unwrap_err()
        .to_string();
    assert!(retry.contains("failed extraction"), "{retry}");
    let pending = app
        .state
        .pipeline
        .process_pending(namespace, &document_id)
        .await
        .unwrap_err()
        .to_string();
    assert!(pending.contains("pending extraction"), "{pending}");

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
    app.state
        .pipeline
        .trash_document(namespace, &trashed)
        .await
        .unwrap();

    let active_only = app.documents(namespace, false, 0, 10).await;
    assert_eq!(active_only.total, 1);
    assert_eq!(active_only.documents[0].id, active);

    let all = app.documents(namespace, true, 0, 10).await;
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

/// A file over the build's limit is a per-file outcome; the rest of the batch
/// is still imported.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn limits_report_each_file_and_do_not_discard_the_batch() {
    let app = App::new().await;
    let namespace = app.collection("Limits").await;

    let huge = app.data_dir().join("huge.bin");
    let file = std::fs::File::create(&huge).unwrap();
    file.set_len(MAX_ORIGINAL_BYTES + 1).unwrap();
    drop(file);
    let missing = app.data_dir().join("missing.pdf");
    let good = app.path("good.txt", NOTE_TXT);

    let report = app.import(namespace, vec![huge, missing, good]).await;
    assert_eq!(report.imported.len(), 1, "the good file is still imported");
    assert_eq!(report.failed.len(), 2);
    let huge_failure = report
        .failed
        .iter()
        .find(|failure| failure.path.file_name().unwrap() == "huge.bin")
        .expect("the oversized file has its own outcome");
    assert!(
        huge_failure.message.contains("larger than the"),
        "{}",
        huge_failure.message
    );
    let missing_failure = report
        .failed
        .iter()
        .find(|failure| failure.path.file_name().unwrap() == "missing.pdf")
        .expect("the missing file has its own outcome");
    assert!(
        missing_failure.message.contains("missing.pdf"),
        "{}",
        missing_failure.message
    );

    let document_id = report.imported[0].document_id.clone();
    app.wait_for_ready(namespace, &document_id).await;
    let all = app.documents(namespace, true, 0, 10).await;
    assert_eq!(all.total, 1, "neither rejected file became a member");
    assert_eq!(all.documents[0].name.as_deref(), Some("good.txt"));
    app.stop().await;
}

/// An extraction that finishes after the document was trashed publishes its
/// result but cannot make the document active.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_extraction_finishing_after_trash_cannot_reactivate() {
    let app = App::new().await;
    let namespace = app.collection("Race").await;
    let path = app.path("text.pdf", TEXT_PDF);

    // Membership first, as an import leaves it, then trash before any worker
    // runs.
    let outcome = app
        .state
        .storage
        .read()
        .await
        .import_original(namespace, &path)
        .await
        .unwrap();
    let document_id = outcome.document.id.clone();
    assert_eq!(outcome.document.result, ResultState::Pending);
    app.state
        .pipeline
        .trash_document(namespace, &document_id)
        .await
        .unwrap();

    // A worker that had already read the source commits its result now.
    let committed = app
        .state
        .storage
        .read()
        .await
        .commit_extraction(
            namespace,
            &document_id,
            xberg_support::text_extraction("late evidence"),
        )
        .await
        .unwrap();
    assert_eq!(committed, CommitOutcome::Written);

    let head = app.head(namespace, &document_id).await;
    assert!(!head.is_active(), "a late result cannot reactivate");
    assert!(matches!(head.result, ResultState::Ready { .. }));
    assert_eq!(app.documents(namespace, false, 0, 10).await.total, 0);
    let all = app.documents(namespace, true, 0, 10).await;
    assert_eq!(all.total, 1);
    assert!(matches!(
        all.documents[0].membership,
        Some(MembershipView::Trashed { .. })
    ));
    assert!(app.search(namespace, "late", 10).await.hits.is_empty());

    // Restoring exposes that late evidence, so it was stored after all.
    app.state
        .pipeline
        .restore_document(namespace, &document_id)
        .await
        .unwrap();
    assert_eq!(
        app.research()
            .read(namespace, &document_id, None, 0, usize::MAX)
            .await
            .unwrap()
            .text(),
        "late evidence"
    );
    app.stop().await;
}

/// Retrying replaces a recorded failure with a real extraction, and only a
/// failed document can be retried.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retry_replaces_a_recorded_failure() {
    let app = App::new().await;
    let namespace = app.collection("Retry").await;
    let path = app.path("text.pdf", TEXT_PDF);

    let outcome = app
        .state
        .storage
        .read()
        .await
        .import_original(namespace, &path)
        .await
        .unwrap();
    let document_id = outcome.document.id.clone();
    // A failure recorded by an older run, which the retry must replace.
    app.state
        .storage
        .read()
        .await
        .commit_failure(
            namespace,
            &document_id,
            FailureKind::Corrupt,
            "a recorded failure",
        )
        .await
        .unwrap();
    assert!(matches!(
        app.head(namespace, &document_id).await.result,
        ResultState::Failed { .. }
    ));

    app.state
        .pipeline
        .retry_extraction(namespace, &document_id)
        .await
        .unwrap();
    let ResultState::Ready { mime, .. } = app.wait_for_ready(namespace, &document_id).await else {
        unreachable!()
    };
    assert_eq!(mime, "application/pdf");
    assert_eq!(
        app.full_text(namespace, &document_id).await,
        "This is a test document with enough characters to count as digital"
    );

    let retry = app
        .state
        .pipeline
        .retry_extraction(namespace, &document_id)
        .await
        .unwrap_err()
        .to_string();
    assert!(retry.contains("failed extraction"), "{retry}");
    let pending = app
        .state
        .pipeline
        .process_pending(namespace, &document_id)
        .await
        .unwrap_err()
        .to_string();
    assert!(pending.contains("pending extraction"), "{pending}");
    app.stop().await;
}

/// A write-capable peer can process a pending original whose importer is
/// unavailable, and the document it produces behaves like any other.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pending_original_is_processed_when_its_importer_is_unavailable() {
    let app = App::new().await;
    let namespace = app.collection("Peer import").await;
    let document_id = app.peer_import(namespace, "peer.pdf", TEXT_PDF).await;

    let head = app.head(namespace, &document_id).await;
    let record = head.record.expect("the synced membership is local");
    assert_eq!(record.name, "peer.pdf");
    assert_ne!(
        record.imported_by,
        app.state.storage.read().await.author_id(),
        "the document was imported by another author"
    );
    assert_eq!(head.result, ResultState::Pending);
    let page = app.documents(namespace, false, 0, 10).await;
    assert_eq!(page.total, 1);
    assert!(matches!(page.documents[0].status, DocumentStatus::Pending));

    app.state
        .pipeline
        .process_pending(namespace, &document_id)
        .await
        .unwrap();
    let ResultState::Ready { mime, units, .. } = app.wait_for_ready(namespace, &document_id).await
    else {
        unreachable!()
    };
    assert_eq!(mime, "application/pdf");
    assert_eq!(units.map(|units| units.total), Some(1));
    assert_eq!(
        app.original(namespace, &document_id).await,
        Some(TEXT_PDF.to_vec())
    );
    assert_eq!(
        app.full_text(namespace, &document_id).await,
        "This is a test document with enough characters to count as digital"
    );

    // A trashed pending document is not explicit work either.
    let second = app
        .state
        .storage
        .read()
        .await
        .import_original(namespace, &app.path("trashed.pdf", b"another original"))
        .await
        .unwrap()
        .document
        .id;
    app.state
        .pipeline
        .trash_document(namespace, &second)
        .await
        .unwrap();
    let pending = app
        .state
        .pipeline
        .process_pending(namespace, &second)
        .await
        .unwrap_err()
        .to_string();
    assert!(pending.contains("active member"), "{pending}");
    app.stop().await;
}

// =============================================================================
// Restart recovery in one process
// =============================================================================

/// An import interrupted after membership is finished by the next startup from
/// the same directory, with no job database.
///
/// The first app is stopped through the public shutdown — the same call the
/// desktop app makes when it exits — so the second app opens the very directory
/// the interrupted run left, in this process, with no child process, no
/// blob-store flush and no settle delay in between.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn interrupted_import_is_finished_on_reopen() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");

    let (namespace, document_id) = {
        let app = App::at(&data).await;
        let namespace = app.collection("Interrupted").await;
        let path = app.path("text.pdf", TEXT_PDF);

        // Membership only: the import is stored and its membership is durable,
        // but no pipeline stage ever runs, so no result exists.
        let outcome = app
            .state
            .storage
            .read()
            .await
            .import_original(namespace, &path)
            .await
            .unwrap();
        assert!(!outcome.duplicate);
        assert_eq!(
            outcome.document.result,
            ResultState::Pending,
            "the file is accepted before it is extracted"
        );
        let document_id = outcome.document.id.clone();
        app.stop().await;
        (namespace, document_id)
    };

    let app = App::at(&data).await;
    let before = app.head(namespace, &document_id).await;
    assert_eq!(before.result, ResultState::Pending);
    assert!(before.is_active());
    assert_eq!(
        app.original(namespace, &document_id).await,
        Some(TEXT_PDF.to_vec()),
        "membership and the original both survived the restart"
    );

    app.state.restore_configs_from_settings().await.unwrap();

    let ResultState::Ready { mime, units, .. } = app.wait_for_ready(namespace, &document_id).await
    else {
        unreachable!()
    };
    assert_eq!(mime, "application/pdf");
    assert_eq!(units.map(|units| units.total), Some(1));
    assert_eq!(
        app.full_text(namespace, &document_id).await,
        "This is a test document with enough characters to count as digital"
    );
    app.wait_for_hits(namespace, "digital", 1).await;

    // The reopened app's evidence is the same extraction the original import
    // would have produced, and the original is still byte-identical.
    let outline: DocumentOutline = app.outline(namespace, &document_id).await;
    assert_eq!(outline.name, "text.pdf");
    assert_eq!(outline.text_bytes, 66);
    assert_eq!(
        app.original(namespace, &document_id).await,
        Some(TEXT_PDF.to_vec())
    );

    // A second restart is as clean as the first: the finished import is not
    // extracted again, and the document is readable straight from its records.
    let revision = app
        .head(namespace, &document_id)
        .await
        .revision()
        .expect("the reopened app published a result")
        .to_string();
    app.stop().await;

    let reopened = App::at(&data).await;
    reopened
        .state
        .restore_configs_from_settings()
        .await
        .unwrap();
    let head = reopened.head(namespace, &document_id).await;
    assert!(
        matches!(head.result, ResultState::Ready { .. }),
        "the result survives the restart: {:?}",
        head.result
    );
    assert_eq!(head.revision(), Some(revision.as_str()));
    assert_eq!(
        reopened.full_text(namespace, &document_id).await,
        "This is a test document with enough characters to count as digital",
        "the evidence is served from what the shutdown left on disk"
    );
    assert_eq!(
        reopened.original(namespace, &document_id).await,
        Some(TEXT_PDF.to_vec())
    );
    reopened.stop().await;
}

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
    let path = app.path("text.pdf", TEXT_PDF);
    let outcome = app
        .state
        .storage
        .read()
        .await
        .import_original(namespace, &path)
        .await
        .unwrap();
    let document_id = outcome.document.id;

    let state = app.state.clone();
    let (first, second) = tokio::join!(state.shutdown(), state.shutdown());
    first.unwrap();
    second.unwrap();
    drop(state);
    drop(app);

    let reopened = App::at(&data).await;
    let head = reopened.head(namespace, &document_id).await;
    assert!(head.is_active(), "membership survived the concurrent stop");
    assert_eq!(head.result, ResultState::Pending);
    assert_eq!(
        reopened.original(namespace, &document_id).await,
        Some(TEXT_PDF.to_vec()),
        "the accepted original is flushed before every shutdown caller returns"
    );
    reopened.stop().await;
}

/// Stopping the app during an extraction leaves a consistent document behind.
///
/// The shutdown cancels the extraction in flight without waiting for Xberg, so
/// the document must still be exactly what an un-extracted member is: readable
/// original, membership intact, and either a complete published result or none
/// at all. The next start finishes the work from the collection's records.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_shutdown_during_extraction_leaves_a_consistent_document() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");

    let (namespace, document_id) = {
        let app = App::at(&data).await;
        let namespace = app.collection("Interrupted extraction").await;
        let report = app
            .import(namespace, vec![app.path("unicode.pdf", UNICODE_PDF)])
            .await;
        assert!(report.failed.is_empty(), "{:?}", report.failed);
        let document_id = report.imported[0].document_id.clone();

        // No waiting for a result: the app is stopped while its extract worker
        // is still inside the extractor.
        app.stop().await;
        (namespace, document_id)
    };

    let reopened = App::at(&data).await;
    let head = reopened.head(namespace, &document_id).await;
    assert!(head.is_active(), "membership survived the interruption");
    assert_eq!(
        reopened.original(namespace, &document_id).await,
        Some(UNICODE_PDF.to_vec()),
        "the accepted original survived the interruption"
    );
    match head.result {
        ResultState::Ready { .. } => {
            // The extraction finished before the shutdown reached it; then its
            // evidence must be complete and readable, not half-written.
            let outline = reopened.outline(namespace, &document_id).await;
            assert_eq!(outline.name, "unicode.pdf");
            assert_eq!(outline.units.map(|units| units.total), Some(3));
            assert_eq!(
                reopened.full_text(namespace, &document_id).await.len(),
                outline.text_bytes
            );
        }
        ResultState::Pending => {
            // The extraction was abandoned, so nothing was published for it.
            // The next startup finishes it from the imported original.
            reopened
                .state
                .restore_configs_from_settings()
                .await
                .unwrap();
            reopened.wait_for_ready(namespace, &document_id).await;
            let outline = reopened.outline(namespace, &document_id).await;
            assert_eq!(outline.units.map(|units| units.total), Some(3));
        }
        other => panic!("an interrupted extraction published {other:?}"),
    }

    reopened.stop().await;
}
