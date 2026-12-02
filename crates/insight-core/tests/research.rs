//! Research over a local collection: ranked search, exact passages and
//! citations, figure access, pagination and the waiting states a peer's
//! partial download produces.
//!
//! Every assertion is about what a caller observes through [`Research`] and
//! [`Storage`]: the ranked hits, the exact bytes a citation resolves to, the
//! figures an extraction carries, and the errors for stale, out-of-range or
//! unauthorised requests. The extractor is the real Xberg profile on real
//! fixtures; a known extraction is published through the public
//! `Storage::publish_extraction` operation when a test needs exact bytes or text
//! past milli's coverage.

mod xberg_support;

use insight_core::extraction::ExtractedFigure;
use insight_core::research::{
    Citation, DocumentStatus, Passage, ResearchError, MAX_FIGURE_BYTES, MAX_PASSAGE_BYTES,
};
use insight_core::MembershipView;
use iroh_docs::NamespaceId;
use xberg_support::{
    text_extraction, App, NOTE_TXT, RESOURCE_PDF, TEXT_PDF, UNICODE_PDF, UNICODE_PDF_REPEATED,
};

/// A citation into one collection's document at one revision.
fn citation(
    namespace: NamespaceId,
    document_id: &str,
    document_name: &str,
    revision: &str,
    start_byte: usize,
    end_byte: usize,
) -> Citation {
    Citation {
        collection_id: namespace.to_string(),
        document_id: document_id.to_string(),
        document_name: document_name.to_string(),
        revision: revision.to_string(),
        start_byte,
        end_byte,
    }
}

/// The exact text of a document's evidence, read through storage and the
/// research operation.
async fn full_text(app: &App, namespace: NamespaceId, document_id: &str) -> String {
    app.research()
        .read(namespace, document_id, None, 0, usize::MAX)
        .await
        .unwrap()
        .text()
}

/// The byte offset of a passage's highlighted text within its document.
///
/// A passage's citation covers the whole window, including its context; the
/// cited text itself is the highlighted run.
fn highlight_start(passage: &Passage) -> usize {
    passage.citation.start_byte
        + passage
            .segments
            .iter()
            .take_while(|segment| !segment.highlight)
            .map(|segment| segment.text.len())
            .sum::<usize>()
}

// =============================================================================
// Search → read → citation
// =============================================================================

/// A body hit resolves to exact canonical Markdown bytes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ranked_hit_resolves_to_the_exact_unicode_passage() {
    let app = App::new().await;
    let namespace = app.collection("Unicode").await;
    let document_id = app
        .import_ready(namespace, "unicode.pdf", UNICODE_PDF)
        .await;

    let response = app.wait_for_hits(namespace, "euros", 1).await;
    assert_eq!(response.total_hits, 1);
    let hit = &response.hits[0];
    assert_eq!(hit.document_id, document_id);
    assert_eq!(hit.document_name, "unicode.pdf");
    assert!(!hit.partially_indexed);

    let outline = app.outline(namespace, &document_id).await;
    assert_eq!(
        hit.revision, outline.revision,
        "the hit names the revision it was indexed from"
    );

    let quote = hit
        .quote
        .as_ref()
        .expect("a content match has an exact quote");
    assert_eq!(quote.document_id, document_id);
    assert_eq!(quote.collection_id, namespace.to_string());
    assert_eq!(quote.revision, outline.revision);

    let text = full_text(&app, namespace, &document_id).await;
    assert_eq!(
        &text[quote.start_byte..quote.end_byte],
        "euros",
        "the quote's offsets select exactly the matched text"
    );
    assert_ne!(
        quote.start_byte,
        text[..quote.start_byte].chars().count(),
        "offsets are UTF-8 bytes, not characters"
    );

    // Open the citation against the same stored Markdown.
    let passage = app
        .research()
        .citation(namespace, quote, 400)
        .await
        .unwrap();
    assert_eq!(passage.quote(), "euros");
    assert_eq!(passage.citation.revision, outline.revision);
    assert_eq!(passage.citation.document_id, document_id);

    // Reading the same range at the same revision returns the same text.
    let exact = app
        .research()
        .read(
            namespace,
            &document_id,
            Some(&outline.revision),
            quote.start_byte,
            5,
        )
        .await
        .unwrap();
    assert_eq!(exact.text(), "euros");
    assert_eq!(exact.citation.start_byte, quote.start_byte);
    assert_eq!(exact.citation.end_byte, quote.end_byte);
    assert_eq!(exact.citation.revision, quote.revision);

    app.stop().await;
}

/// Every search hit quotes exact bytes from its own indexed extraction.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn search_hits_cite_their_own_extractions() {
    let app = App::new().await;
    let namespace = app.collection("Ranked").await;

    let sparse = app
        .known_document(
            namespace,
            "sparse.txt",
            b"the sparse original",
            text_extraction("evidence appears exactly once in this document"),
        )
        .await;
    let dense = app
        .known_document(
            namespace,
            "dense.txt",
            b"the dense original",
            text_extraction("evidence evidence evidence evidence evidence fills this document"),
        )
        .await;
    app.reindex(namespace).await;

    let response = app.wait_for_hits(namespace, "evidence", 2).await;
    assert_eq!(response.total_hits, 2);
    assert_eq!(
        response
            .hits
            .iter()
            .map(|hit| hit.document_id.clone())
            .collect::<std::collections::BTreeSet<_>>(),
        std::collections::BTreeSet::from([sparse, dense])
    );

    for hit in &response.hits {
        assert!(hit.score > 0.0);
        let quote = hit.quote.as_ref().expect("a body match has a quote");
        let outline = app.outline(namespace, &hit.document_id).await;
        assert_eq!(quote.revision, hit.revision);
        assert_eq!(hit.revision, outline.revision);
        let passage = app.research().citation(namespace, quote, 40).await.unwrap();
        assert_eq!(passage.quote(), "evidence");
        assert_eq!(passage.citation.revision, hit.revision);
    }

    app.stop().await;
}

/// A filename-only hit has no body quote and no fabricated passage.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn filename_only_hit_has_no_body_quote() {
    let app = App::new().await;
    let namespace = app.collection("Names").await;
    let document_id = app
        .import_ready(namespace, "quarterly_report.pdf", TEXT_PDF)
        .await;

    let response = app.wait_for_hits(namespace, "quarterly", 1).await;
    let hit = &response.hits[0];
    assert_eq!(hit.document_id, document_id);
    assert_eq!(hit.document_name, "quarterly_report.pdf");
    assert!(
        hit.quote.is_none(),
        "a name-only match must not pretend the body matched"
    );
    assert!(
        hit.passage
            .segments
            .iter()
            .all(|segment| !segment.highlight),
        "there is no highlighted body text: {:?}",
        hit.passage.segments
    );
    let text = full_text(&app, namespace, &document_id).await;
    assert!(
        !text.to_lowercase().contains("quarterly"),
        "the body really does not contain the query"
    );
    assert_eq!(hit.passage.citation.start_byte, 0);
    assert_eq!(hit.passage.citation.end_byte, text.len());
    assert_eq!(hit.passage.text(), text);
    assert!(!hit.passage.has_more_before);
    assert!(!hit.passage.has_more_after);

    app.stop().await;
}

/// Repeated passages have distinct citations into the stored Markdown.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn repeated_passages_keep_distinct_utf8_citations() {
    let app = App::new().await;
    let namespace = app.collection("Repeated").await;
    let document_id = app
        .import_ready(namespace, "unicode.pdf", UNICODE_PDF)
        .await;
    let text = full_text(&app, namespace, &document_id).await;
    let outline = app.outline(namespace, &document_id).await;

    let starts: Vec<_> = text
        .match_indices(UNICODE_PDF_REPEATED)
        .map(|(start, _)| start)
        .collect();
    assert_eq!(starts.len(), 3);
    for start in starts {
        let quote = citation(
            namespace,
            &document_id,
            "unicode.pdf",
            &outline.revision,
            start,
            start + UNICODE_PDF_REPEATED.len(),
        );
        let cited = app.research().citation(namespace, &quote, 0).await.unwrap();
        assert_eq!(cited.quote(), UNICODE_PDF_REPEATED);
        assert_eq!(cited.citation.start_byte, start);
        assert_eq!(cited.citation.end_byte, start + UNICODE_PDF_REPEATED.len());
    }

    let response = app.wait_for_hits(namespace, "café", 1).await;
    let quote = response.hits[0].quote.as_ref().expect("the body matched");
    assert_eq!(&text[quote.start_byte..quote.end_byte], "café");
    let opened = app.research().citation(namespace, quote, 0).await.unwrap();
    assert_eq!(opened.quote(), "café");
    assert_eq!(highlight_start(&opened), quote.start_byte);

    app.stop().await;
}

/// A document past milli's per-field position limit is marked partial, yet its
/// whole text is retained and the tail is readable and literally findable.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn full_text_tail_is_readable_and_findable_beyond_the_index() {
    let app = App::new().await;
    let namespace = app.collection("Long").await;
    let text = format!("{}tailmarker at the very end", "word ".repeat(66_000));
    let document_id = app
        .known_document(
            namespace,
            "long.txt",
            b"an original whose text is synthetic",
            text_extraction(&text),
        )
        .await;
    app.reindex(namespace).await;

    // Early content is indexed and the document is marked partial.
    let response = app.wait_for_hits(namespace, "word", 1).await;
    assert!(
        response.hits[0].partially_indexed,
        "the tail is outside milli's coverage"
    );
    let outline = app.outline(namespace, &document_id).await;
    assert_eq!(outline.text_bytes, text.len());
    assert_eq!(
        outline.partially_indexed,
        Some(true),
        "the reader is told coverage is partial"
    );
    let listing = app.documents(namespace, false, 0, 10).await;
    assert_eq!(listing.documents[0].partially_indexed, Some(true));

    // The indexed coverage really does end before the tail.
    assert!(
        app.search(namespace, "tailmarker", 10)
            .await
            .hits
            .is_empty(),
        "the tail is not in the search index"
    );

    // Literal find-in-document reaches the tail.
    let found = app
        .research()
        .find(namespace, &document_id, "tailmarker", 5, 20)
        .await
        .unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].quote(), "tailmarker");
    let tail = text.find("tailmarker").unwrap();
    assert_eq!(highlight_start(&found[0]), tail);
    assert_eq!(&text[tail..tail + "tailmarker".len()], "tailmarker");
    assert_eq!(
        found[0].citation.start_byte,
        tail - 20,
        "the passage keeps its context before the match"
    );

    // A citation into the tail resolves, and reading the tail returns the end.
    let quote = citation(
        namespace,
        &document_id,
        "long.txt",
        &outline.revision,
        tail,
        tail + "tailmarker".len(),
    );
    let cited = app
        .research()
        .citation(namespace, &quote, 10)
        .await
        .unwrap();
    assert_eq!(cited.quote(), "tailmarker");
    let tail_read = app
        .research()
        .read(namespace, &document_id, Some(&outline.revision), tail, 100)
        .await
        .unwrap();
    assert_eq!(tail_read.text(), "tailmarker at the very end");
    assert!(!tail_read.has_more_after, "this read reaches the end");
    assert_eq!(tail_read.citation.end_byte, text.len());
    assert!(tail_read.has_more_before);

    // A whole-document read is bounded, and says more follows.
    let head = app
        .research()
        .read(namespace, &document_id, None, 0, usize::MAX)
        .await
        .unwrap();
    assert_eq!(head.citation.end_byte, MAX_PASSAGE_BYTES);
    assert!(head.has_more_after);

    app.stop().await;
}

/// A citation from older evidence is refused rather than applied to new text.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stale_citation_and_index_record_are_refused() {
    let app = App::new().await;
    let namespace = app.collection("Retained").await;
    let document_id = app
        .import_ready(namespace, "resource.pdf", RESOURCE_PDF)
        .await;

    let response = app.wait_for_hits(namespace, "figure", 1).await;
    let old_quote = response.hits[0]
        .quote
        .clone()
        .expect("a body match has a quote");
    let old = app.outline(namespace, &document_id).await;
    assert_eq!(old.figures.len(), 1);

    // A re-extraction wins for current reads; the old root stays retained.
    let new_revision = app
        .commit_text(
            namespace,
            &document_id,
            "replacement evidence for the reader",
        )
        .await;
    assert_ne!(old.revision, new_revision);
    assert_eq!(
        full_text(&app, namespace, &document_id).await,
        "replacement evidence for the reader"
    );

    assert!(matches!(
        app.research().citation(namespace, &old_quote, 40).await,
        Err(ResearchError::StaleRevision { .. })
    ));
    assert!(matches!(
        app.research()
            .read(namespace, &document_id, Some(&old.revision), 0, 10)
            .await,
        Err(ResearchError::StaleRevision { .. })
    ));
    assert!(matches!(
        app.research()
            .figure(namespace, &document_id, &old.revision, 0)
            .await,
        Err(ResearchError::StaleRevision { .. })
    ));
    assert!(matches!(
        app.research()
            .figure(namespace, &document_id, &new_revision, 0)
            .await,
        Err(ResearchError::InvalidRange { .. })
    ));

    // A revision the document does not retain is refused, not applied to the
    // current text.
    let unknown = Citation {
        revision: "not-a-retained-root".into(),
        ..old_quote.clone()
    };
    assert!(matches!(
        app.research().citation(namespace, &unknown, 10).await,
        Err(ResearchError::StaleRevision { .. })
    ));
    assert!(matches!(
        app.research()
            .read(namespace, &document_id, Some("not-a-retained-root"), 0, 10)
            .await,
        Err(ResearchError::StaleRevision { .. })
    ));
    assert!(matches!(
        app.research()
            .figure(namespace, &document_id, "not-a-retained-root", 0)
            .await,
        Err(ResearchError::StaleRevision { .. })
    ));

    assert!(app.search(namespace, "figure", 10).await.hits.is_empty());

    // Rebuilding from storage serves the selected root.
    app.reindex(namespace).await;
    let refreshed = app.wait_for_hits(namespace, "replacement", 1).await;
    assert_eq!(refreshed.hits[0].revision, new_revision);
    assert_eq!(
        refreshed.hits[0]
            .quote
            .as_ref()
            .expect("a body match has a quote")
            .revision,
        new_revision
    );

    app.stop().await;
}

/// Ranges that are not a range of the evidence — past its end, inverted, or
/// inside a multi-byte character — are refused instead of sliced.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn invalid_and_oversized_ranges_are_refused() {
    let app = App::new().await;
    let namespace = app.collection("Ranges").await;
    let document_id = app.import_ready(namespace, "note.txt", NOTE_TXT).await;
    // Multi-byte text so a byte offset can fall inside a character: `é` is two
    // bytes, so offset 1 is not a boundary.
    let revision = app
        .commit_text(namespace, &document_id, "éclat de preuve")
        .await;
    let text = full_text(&app, namespace, &document_id).await;
    assert_eq!(text, "éclat de preuve");
    let len = text.len();
    assert_eq!(
        text.chars().count(),
        len - 1,
        "one character in the text is two bytes"
    );

    // A range past the end of the evidence.
    assert!(matches!(
        app.research()
            .citation(
                namespace,
                &citation(namespace, &document_id, "note.txt", &revision, 0, len + 1),
                10,
            )
            .await,
        Err(ResearchError::InvalidRange { .. })
    ));
    // An inverted range.
    assert!(matches!(
        app.research()
            .citation(
                namespace,
                &citation(namespace, &document_id, "note.txt", &revision, 5, 2),
                10,
            )
            .await,
        Err(ResearchError::InvalidRange { .. })
    ));
    // A read starting past the end.
    assert!(matches!(
        app.research()
            .read(namespace, &document_id, None, len + 1, 10)
            .await,
        Err(ResearchError::InvalidRange { .. })
    ));
    // A read starting inside a multi-byte character.
    assert!(matches!(
        app.research()
            .read(namespace, &document_id, None, 1, 10)
            .await,
        Err(ResearchError::InvalidRange { .. })
    ));

    // A citation whose endpoints are not UTF-8 byte offsets of the stored text
    // must be refused, not snapped to the nearest characters: silently applying
    // it would cite bytes the caller did not name.
    let inside_character = citation(namespace, &document_id, "note.txt", &revision, 1, 4);
    let inside = app
        .research()
        .citation(namespace, &inside_character, 10)
        .await;
    assert!(
        matches!(&inside, Err(ResearchError::InvalidRange { .. })),
        "bytes 1..4 are not a range of {text:?}, so they must be refused rather than \
         snapped to whole characters; got {inside:?}"
    );

    // A huge `max_bytes` is clamped to the largest window, not honoured.
    let bounded = app
        .research()
        .read(namespace, &document_id, None, 0, usize::MAX)
        .await
        .unwrap();
    assert_eq!(bounded.citation.start_byte, 0);
    assert_eq!(bounded.citation.end_byte, len);
    assert_eq!(bounded.text(), text);

    app.stop().await;
}

/// Trash hides a document from search, reading and figures immediately, even
/// while the local index still holds its record; restore brings the same
/// revision back.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn trash_immediately_hides_stale_search_results_and_figures() {
    let app = App::new().await;
    let namespace = app.collection("Hidden").await;
    let document_id = app
        .import_ready(namespace, "resource.pdf", RESOURCE_PDF)
        .await;
    let response = app.wait_for_hits(namespace, "figure", 1).await;
    let quote = response.hits[0].quote.clone().expect("a body match");
    let outline = app.outline(namespace, &document_id).await;
    assert_eq!(outline.figures.len(), 1);

    app.state
        .pipeline
        .trash_document(namespace, &document_id)
        .await
        .unwrap();

    assert!(
        app.search(namespace, "figure", 10).await.hits.is_empty(),
        "a stale index record cannot disclose a trashed document"
    );
    assert!(matches!(
        app.research()
            .figure(namespace, &document_id, &outline.revision, 0)
            .await,
        Err(ResearchError::NotFound { .. })
    ));
    assert!(matches!(
        app.research()
            .read(namespace, &document_id, None, 0, 100)
            .await,
        Err(ResearchError::NotFound { .. })
    ));
    assert!(matches!(
        app.research().citation(namespace, &quote, 100).await,
        Err(ResearchError::NotFound { .. })
    ));
    assert_eq!(app.documents(namespace, false, 0, 10).await.total, 0);

    app.state
        .pipeline
        .restore_document(namespace, &document_id)
        .await
        .unwrap();

    // Reading and figures are served from the unchanged result immediately.
    let figure = app
        .research()
        .figure(namespace, &document_id, &outline.revision, 0)
        .await
        .unwrap();
    assert_eq!(figure.mime, "image/jpeg");
    let cited = app
        .research()
        .citation(namespace, &quote, 100)
        .await
        .unwrap();
    assert_eq!(cited.citation.revision, outline.revision);
    assert_eq!(cited.quote().to_lowercase(), "figure");
    app.wait_for_hits(namespace, "figure", 1).await;

    app.stop().await;
}

/// Two collections that share an original stay scoped: search, citations and
/// figures only serve documents of the collection they were asked about.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_collections_scope_citations_and_figure_access() {
    let app = App::new().await;
    let left = app.collection("Left").await;
    let right = app.collection("Right").await;

    let shared_path = app.path("resource.pdf", RESOURCE_PDF);
    let shared_left = app.import(left, vec![shared_path.clone()]).await;
    let shared_right = app.import(right, vec![shared_path]).await;
    assert!(shared_left.failed.is_empty(), "{:?}", shared_left.failed);
    assert!(shared_right.failed.is_empty(), "{:?}", shared_right.failed);
    let shared = shared_left.imported[0].document_id.clone();
    assert_eq!(shared_right.imported[0].document_id, shared);

    let left_only = app.import_ready(left, "note.txt", NOTE_TXT).await;
    let right_only = app
        .import_ready(
            right,
            "beta.txt",
            b"unique beta marker in the right collection",
        )
        .await;
    app.wait_for_ready(left, &shared).await;
    app.wait_for_ready(right, &shared).await;

    // Search is scoped to one collection.
    app.wait_for_hits(left, "figure", 1).await;
    app.wait_for_hits(left, "second", 1).await;
    app.wait_for_hits(right, "beta", 1).await;
    assert!(
        app.search(left, "beta", 10).await.hits.is_empty(),
        "the right collection's document is not visible here"
    );
    assert!(
        app.search(right, "second", 10).await.hits.is_empty(),
        "the left collection's document is not visible here"
    );

    // A citation that names another collection is refused even when its
    // document happens to exist here.
    let right_hit = app.wait_for_hits(right, "beta", 1).await;
    let right_quote = right_hit.hits[0].quote.clone().expect("a body match");
    let forged_collection = citation(
        right,
        &right_only,
        "beta.txt",
        &right_quote.revision,
        right_quote.start_byte,
        right_quote.end_byte,
    );
    assert!(matches!(
        app.research().citation(left, &forged_collection, 10).await,
        Err(ResearchError::NotFound { .. })
    ));
    // A citation of a document that this collection does not have is refused.
    let foreign_document = citation(
        left,
        &right_only,
        "beta.txt",
        &right_quote.revision,
        right_quote.start_byte,
        right_quote.end_byte,
    );
    assert!(matches!(
        app.research().citation(left, &foreign_document, 10).await,
        Err(ResearchError::NotFound { .. })
    ));

    // Figures are addressed by document, revision and occurrence within the
    // requested collection.
    let outline = app.outline(left, &shared).await;
    let figure = app
        .research()
        .figure(left, &shared, &outline.revision, 0)
        .await
        .unwrap();
    assert_eq!(figure.mime, "image/jpeg");
    // An occurrence the evidence does not have is an out-of-range request, not
    // content that is still arriving and not a verdict about the extraction.
    let missing = app
        .research()
        .figure(left, &shared, &outline.revision, outline.figures.len())
        .await
        .unwrap_err();
    assert!(
        matches!(missing, ResearchError::InvalidRange { .. }),
        "{missing}"
    );
    // Each collection's independently completed run has its own identity.
    let right_outline = app.outline(right, &shared).await;
    let same = app
        .research()
        .figure(right, &shared, &right_outline.revision, 0)
        .await
        .unwrap();
    assert_eq!(same.bytes, figure.bytes);
    // A document only in one collection is not reachable through the other.
    let left_outline = app.outline(left, &left_only).await;
    assert!(matches!(
        app.research()
            .figure(right, &left_only, &left_outline.revision, 0)
            .await,
        Err(ResearchError::NotFound { .. })
    ));

    // Trash in one collection hides it there and leaves the other readable.
    app.state
        .pipeline
        .trash_document(left, &shared)
        .await
        .unwrap();
    assert!(matches!(
        app.research()
            .figure(left, &shared, &outline.revision, 0)
            .await,
        Err(ResearchError::NotFound { .. })
    ));
    assert!(app
        .research()
        .figure(right, &shared, &right_outline.revision, 0)
        .await
        .is_ok());
    assert!(app.search(left, "figure", 10).await.hits.is_empty());
    app.wait_for_hits(right, "figure", 1).await;

    app.stop().await;
}

/// Rebuilding the disposable index uses the stored evidence at its published
/// revision and never runs the extractor again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn index_rebuild_uses_ready_evidence_without_extracting() {
    let app = App::new().await;
    let namespace = app.collection("Rebuild").await;
    let document_id = app.import_ready(namespace, "text.pdf", TEXT_PDF).await;

    // Known evidence: if a rebuild extracted again, this text would be
    // replaced by the PDF's real text and the revision would change.
    let known = "known evidence that only storage holds";
    let revision = app.commit_text(namespace, &document_id, known).await;
    app.reindex(namespace).await;
    app.wait_for_hits(namespace, "known", 1).await;

    let removed = app
        .state
        .index_worker
        .delete_collection(namespace.to_string())
        .await
        .unwrap();
    assert!(removed >= 1, "the collection's index records were dropped");
    assert!(
        app.search(namespace, "known", 10).await.hits.is_empty(),
        "the disposable index is gone"
    );

    // No network, no extraction: only the collection's stored extraction.
    app.state
        .pipeline
        .resume_collection(namespace, &app.state.search)
        .await
        .unwrap();

    let rebuilt = app.wait_for_hits(namespace, "known", 1).await;
    assert_eq!(
        rebuilt.hits[0].revision, revision,
        "the rebuilt index names the published revision"
    );
    let cited = app
        .research()
        .citation(
            namespace,
            rebuilt.hits[0].quote.as_ref().expect("a body match"),
            40,
        )
        .await
        .unwrap();
    assert_eq!(cited.quote(), "known");
    assert_eq!(full_text(&app, namespace, &document_id).await, known);
    assert_eq!(
        app.head(namespace, &document_id).await.revision(),
        Some(revision.as_str()),
        "the selected extraction was not rewritten"
    );
    assert_eq!(
        app.original(namespace, &document_id).await,
        Some(TEXT_PDF.to_vec()),
        "the original is untouched"
    );

    app.stop().await;
}

/// The document listing is paginated over its stored summaries and keeps a
/// stable order.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn documents_pagination_is_bounded_and_ordered() {
    let app = App::new().await;
    let namespace = app.collection("Pages").await;

    let names = [
        "alpha.txt",
        "bravo.txt",
        "charlie.txt",
        "delta.txt",
        "echo.txt",
    ];
    let mut ids = Vec::new();
    for (index, name) in names.iter().enumerate() {
        let bytes = format!("document number {index} in the paging test");
        ids.push(app.import_ready(namespace, name, bytes.as_bytes()).await);
    }
    app.state
        .pipeline
        .trash_document(namespace, &ids[2])
        .await
        .unwrap();

    let first = app.documents(namespace, false, 0, 2).await;
    assert_eq!(first.total, 4, "the trashed document is not listed");
    assert_eq!(first.documents.len(), 2);
    assert_eq!(first.documents[0].name.as_deref(), Some("alpha.txt"));
    assert_eq!(first.documents[1].name.as_deref(), Some("bravo.txt"));

    let second = app.documents(namespace, false, 2, 2).await;
    assert_eq!(second.total, 4);
    assert_eq!(
        second
            .documents
            .iter()
            .map(|summary| summary.name.as_deref().unwrap())
            .collect::<Vec<_>>(),
        vec!["delta.txt", "echo.txt"],
        "the next page continues the order"
    );

    let empty = app.documents(namespace, false, 4, 2).await;
    assert_eq!(empty.total, 4);
    assert!(empty.documents.is_empty());
    let zero_limit = app.documents(namespace, false, 0, 0).await;
    assert_eq!(zero_limit.total, 4);
    assert!(zero_limit.documents.is_empty());

    let all = app.documents(namespace, true, 0, 10).await;
    assert_eq!(all.total, 5);
    assert_eq!(
        all.documents
            .iter()
            .map(|summary| summary.name.as_deref().unwrap())
            .collect::<Vec<_>>(),
        names,
        "all members, in name order"
    );
    assert!(matches!(
        all.documents[2].membership,
        Some(MembershipView::Trashed { .. })
    ));

    app.stop().await;
}

/// Content a peer has not delivered yet is reported as waiting, never as empty
/// text or a missing document.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn waiting_states_describe_missing_content() {
    let app = App::new().await;
    let namespace = app.collection("Waiting").await;

    // A membership key whose record content has not arrived: the document is a
    // member, but nothing can yet be said about it.
    let unknown_membership = app
        .membership_without_content(namespace, "unreadable.pdf")
        .await;
    let all = app.documents(namespace, true, 0, 10).await;
    assert_eq!(all.total, 1);
    let summary = &all.documents[0];
    assert_eq!(summary.id, unknown_membership);
    assert_eq!(summary.name, None, "no name is invented");
    assert_eq!(summary.membership, None);
    assert!(matches!(summary.status, DocumentStatus::WaitingForContent));
    assert_eq!(
        app.documents(namespace, false, 0, 10).await.total,
        1,
        "a known entry whose membership is still arriving is visible, not hidden as missing"
    );
    let read = app
        .research()
        .read(namespace, &unknown_membership, None, 0, 100)
        .await;
    assert!(
        matches!(&read, Err(ResearchError::WaitingForContent { .. })),
        "a missing download is waiting for content, not a missing document: {read:?}"
    );
    assert!(matches!(
        app.research().outline(namespace, &unknown_membership).await,
        Err(ResearchError::WaitingForContent { .. })
    ));
    assert!(app
        .research()
        .figure(namespace, &unknown_membership, "any-revision", 0)
        .await
        .is_err());

    app.stop().await;
}

// =============================================================================
// Figures
// =============================================================================

/// A figure larger than the bound is refused from its stored size, before any
/// of its bytes are read.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_oversized_figure_is_refused_from_its_stored_size() {
    let app = App::new().await;
    let namespace = app.collection("Oversize").await;

    let document_id = app
        .known_document(
            namespace,
            "oversize.txt",
            b"an original whose figure is over the bound",
            insight_core::extraction::Extraction {
                mime: "text/plain".into(),
                text: "text with one over-sized figure".into(),
                figures: vec![ExtractedFigure {
                    bytes: vec![0u8; MAX_FIGURE_BYTES as usize + 1],
                    mime: "image/png".into(),
                }],
                diagnostics: Default::default(),
            },
        )
        .await;
    let revision = app.outline(namespace, &document_id).await.revision;

    let error = app
        .research()
        .figure(namespace, &document_id, &revision, 0)
        .await
        .unwrap_err();
    match error {
        ResearchError::FigureTooLarge {
            document_id: cited,
            len,
            limit,
        } => {
            assert_eq!(cited, document_id);
            assert_eq!(len, MAX_FIGURE_BYTES + 1);
            assert_eq!(limit, MAX_FIGURE_BYTES);
        }
        other => panic!("an over-sized figure is refused, not served: {other}"),
    }

    app.stop().await;
}

// =============================================================================
// Exact quotes through the whole read path
// =============================================================================

/// A ranked hit on text the tokenizer normalizes resolves to the exact matched
/// bytes of the stored evidence, whatever normalization did: accents before and
/// inside the hit, an expanded ligature, a compatibility ligature, a match that
/// spans several tokens, and non-Latin text. Opening each citation returns the
/// same bytes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ranked_unicode_quotes_resolve_to_the_matched_bytes() {
    let app = App::new().await;
    let namespace = app.collection("Quotes").await;
    let text = "Résumé déjà vu: le café de l'Œuvre, ﬁnalement, à Tokyo et 東京, \
                the state-of-the-art system.";
    let document_id = app
        .known_document(
            namespace,
            "unicode.txt",
            b"original bytes for the quote test",
            text_extraction(text),
        )
        .await;
    app.reindex(namespace).await;

    for (query, expected) in [
        ("café", "café"),
        ("œuvre", "Œuvre"),
        ("finalement", "ﬁnalement"),
        ("東京", "東京"),
        ("Résumé", "Résumé"),
        ("\"state of the art\"", "state-of-the-art"),
    ] {
        let response = app.wait_for_hits(namespace, query, 1).await;
        let hit = &response.hits[0];
        assert_eq!(hit.document_id, document_id, "{query:?}");
        let quote = hit
            .quote
            .as_ref()
            .unwrap_or_else(|| panic!("{query:?} is a body match"));
        assert_eq!(quote.revision, hit.revision, "{query:?}");
        assert_eq!(
            &text[quote.start_byte..quote.end_byte],
            expected,
            "{query:?} quotes exactly the stored bytes it matched"
        );
        assert!(
            text.is_char_boundary(quote.start_byte) && text.is_char_boundary(quote.end_byte),
            "{query:?} quotes whole characters"
        );

        let opened = app.research().citation(namespace, quote, 20).await.unwrap();
        assert_eq!(opened.quote(), expected, "{query:?}");
        assert_eq!(opened.citation.revision, quote.revision);
        assert!(opened.citation.start_byte <= quote.start_byte);
        assert!(opened.citation.end_byte >= quote.end_byte);
    }

    // A combining mark that normalization drops is not invented back into the
    // quote: the quote is the stored bytes of the matched word, and the
    // citation resolves to them.
    let combining = "Le cafe\u{301} est bon.";
    let combining_document = app
        .known_document(
            namespace,
            "combining.txt",
            b"original bytes with a decomposed accent",
            text_extraction(combining),
        )
        .await;
    app.reindex(namespace).await;
    let response = app.wait_for_hits(namespace, "café", 2).await;
    let hit = response
        .hits
        .iter()
        .find(|hit| hit.document_id == combining_document)
        .expect("the decomposed word matched");
    let quote = hit.quote.as_ref().expect("a body match");
    assert_eq!(&combining[quote.start_byte..quote.end_byte], "cafe");
    let opened = app.research().citation(namespace, quote, 0).await.unwrap();
    assert_eq!(opened.quote(), "cafe");
    assert_eq!(opened.citation.document_id, combining_document);

    app.stop().await;
}
