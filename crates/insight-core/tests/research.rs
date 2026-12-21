//! Research over a local collection: ranked search, exact passages and
//! citations, figure access, pagination and the waiting states a peer's
//! partial download produces.
//!
//! Assertions use the public research, storage and catalog operations: ranked
//! hits, the exact bytes a citation resolves to, figures carried by an
//! extraction, file summaries, and errors for out-of-range or
//! unauthorised requests. The extractor is the real Xberg profile on real
//! fixtures; a known extraction is published through the public
//! `Storage::publish_extraction` operation when a test needs exact bytes or text
//! past milli's coverage.

mod xberg_support;

use insight_core::pipeline::SearchState;
use insight_core::research::{
    Citation, ExtractionRange, FileExtraction, FileStatus, ResearchError, MAX_PASSAGE_BYTES,
};
use insight_core::search::indexed_file_ids;
use insight_core::MembershipView;
use iroh_docs::NamespaceId;
use tokio::io::AsyncReadExt;
use xberg_support::{
    text_extraction, App, NOTE_TXT, RESOURCE_PDF, TEXT_PDF, UNICODE_PDF, UNICODE_PDF_REPEATED,
};

/// Open a search result's exact range in the desktop reader.
async fn open_quote(app: &App, namespace: NamespaceId, quote: &Citation) -> FileExtraction {
    app.research()
        .extraction(
            namespace,
            &quote.file_id,
            Some(&quote.revision),
            &[ExtractionRange {
                start_byte: quote.start_byte,
                end_byte: quote.end_byte,
            }],
        )
        .await
        .unwrap()
}

/// The exact canonical Markdown served by the ordinary reader.
async fn full_text(app: &App, namespace: NamespaceId, file_id: &str) -> String {
    app.extraction(namespace, file_id).await.markdown
}

// =============================================================================
// Search → read → citation
// =============================================================================

/// A body hit resolves to exact canonical Markdown bytes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ranked_hit_resolves_to_the_exact_unicode_passage() {
    let app = App::new().await;
    let namespace = app.collection("Unicode").await;
    let file_id = app.import_file(namespace, "unicode.pdf", UNICODE_PDF).await;

    let response = app.wait_for_hits(namespace, "euros", 1).await;
    assert_eq!(response.total_hits, 1);
    let hit = &response.hits[0];
    assert_eq!(hit.file_id, file_id);
    assert_eq!(hit.file_name, "unicode.pdf");
    assert!(!hit.partially_indexed);

    let extraction = app.extraction(namespace, &file_id).await;
    assert_eq!(
        hit.revision, extraction.revision,
        "the hit names the revision it was indexed from"
    );

    let (quote, _) = hit
        .passage
        .quote()
        .expect("a content match has an exact quote");
    assert_eq!(quote.file_id, file_id);
    assert_eq!(quote.collection_id, namespace.to_string());
    assert_eq!(quote.revision, extraction.revision);

    let text = full_text(&app, namespace, &file_id).await;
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
    let opened = open_quote(&app, namespace, &quote).await;
    assert_eq!(opened.markdown, text);
    assert_eq!(opened.revision, extraction.revision);
    assert_eq!(opened.file_id, file_id);

    // Reading the same range at the same revision returns the same text.
    let exact = app
        .research()
        .read(namespace, &file_id, quote.start_byte, 5)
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
        .known_file(
            namespace,
            "sparse.txt",
            b"the sparse original",
            text_extraction("evidence appears exactly once in this file"),
        )
        .await;
    let dense = app
        .known_file(
            namespace,
            "dense.txt",
            b"the dense original",
            text_extraction("evidence evidence evidence evidence evidence fills this file"),
        )
        .await;
    let response = app.wait_for_hits(namespace, "evidence", 2).await;
    assert_eq!(response.total_hits, 2);
    assert_eq!(
        response
            .hits
            .iter()
            .map(|hit| hit.file_id.clone())
            .collect::<std::collections::BTreeSet<_>>(),
        std::collections::BTreeSet::from([sparse, dense])
    );

    for hit in &response.hits {
        assert!(hit.score > 0.0);
        let extraction = app.extraction(namespace, &hit.file_id).await;
        assert_eq!(hit.revision, extraction.revision);
        let matches: Vec<_> = extraction.markdown.match_indices("evidence").collect();
        assert_eq!(hit.match_count, matches.len());
        let (quote, text) = hit.passage.quote().expect("a body match has a quote");
        assert_eq!(text, "evidence");
        assert!(matches.contains(&(quote.start_byte, text.as_str())));
        assert_eq!(quote.revision, hit.revision);
        let opened = open_quote(&app, namespace, &quote).await;
        assert_eq!(&opened.markdown[quote.start_byte..quote.end_byte], text);
        assert_eq!(opened.revision, hit.revision);
    }

    app.stop().await;
}

/// Search pages count ranked files even when they contain many matches.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn search_tool_pages_files_not_passages() {
    use insight_core::tools::{SearchArgs, SearchCollection, ToolState};
    use rig::tool::{Tool, ToolContext};
    use std::collections::{BTreeMap, BTreeSet};

    let app = App::new().await;
    let namespace = app.collection("Pages").await;
    let mut expected = BTreeMap::new();
    for i in 0..11 {
        let name = format!("report-{i}.txt");
        let count = if i == 0 { 1_000 } else { 2 };
        let id = app
            .known_file(
                namespace,
                &name,
                name.as_bytes(),
                text_extraction(&"evidence ".repeat(count)),
            )
            .await;
        expected.insert(id, count);
    }
    app.wait_for_pipeline_idle(namespace).await;
    let search = SearchCollection::new(ToolState::new(
        &app.state,
        namespace.to_string(),
        Default::default(),
    ));
    let page = async |offset| {
        search
            .call(
                &mut ToolContext::new(),
                SearchArgs {
                    query: "evidence".into(),
                    offset,
                },
            )
            .await
            .unwrap()
    };
    let first = page(None).await;
    assert_eq!(first.total_hits, 11);
    assert_eq!(first.hits.len(), 10);
    assert_eq!(first.next_offset, Some(10));
    let last = page(first.next_offset).await;
    assert_eq!(last.hits.len(), 1);
    assert_eq!(last.next_offset, None);
    let mut handles = BTreeSet::new();
    for hit in first.hits.iter().chain(&last.hits) {
        let id = &hit.passage.citation.file_id;
        assert_eq!(expected.remove(id), Some(hit.match_count));
        for handle in hit
            .passage
            .segments
            .iter()
            .filter_map(|s| s.handle.as_ref())
        {
            assert!(handles.insert(handle));
        }
    }
    assert!(expected.is_empty());

    let past_end = page(Some(11)).await;
    assert!(past_end.hits.is_empty());
    assert_eq!(past_end.next_offset, None);
    app.stop().await;
}

/// Paragraphs stay intact and an inline image gets its own marker.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rereading_markdown_issues_fresh_paragraph_and_image_markers() {
    use insight_core::tools::{BrowseArgs, BrowseCollection, ReadArgs, ReadDocument, ToolState};
    use rig::tool::{Tool, ToolContext};

    let app = App::new().await;
    let namespace = app.collection("Markdown evidence").await;
    let text = concat!(
        "# Café. Résumé.\n\n",
        "First “quoted” sentence. 第二句。 Last sentence!\n\n",
        "- An item. Two sentences.\n  - Nested item.\n- Another item.\n\n",
        "> A quote. Another sentence.\n\n",
        "| Year | Revenue |\n| --- | ---: |\n| 2025 | €1.2m |\n| 2026 | €1.4m |\n\n",
        "```txt\nA line. Another line. ![literal](example.png)\n```\n\n",
        "Before ![photo **alt**](image_0.png \"caption\") after.\n",
    );
    let file = app
        .known_file(namespace, "note.txt", b"markdown", text_extraction(text))
        .await;
    app.wait_for_pipeline_idle(namespace).await;
    let state = ToolState::new(&app.state, namespace.to_string(), Default::default());
    let list = BrowseCollection::new(state.clone())
        .call(&mut ToolContext::new(), BrowseArgs::default())
        .await
        .unwrap();
    assert_eq!(list.page.files[0].id, file);
    let tool = ReadDocument::new(state);
    let read = async || {
        let output = tool
            .call(
                &mut ToolContext::new(),
                ReadArgs {
                    document: list.sources[0],
                    offset: None,
                    max_bytes: None,
                },
            )
            .await
            .unwrap();
        output.passage
    };
    let (a, b) = tokio::join!(read(), read());
    let expected = [
        "# Café. Résumé.",
        "First “quoted” sentence. 第二句。 Last sentence!",
        "- An item. Two sentences.",
        "- Nested item.",
        "- Another item.",
        "A quote. Another sentence.",
        "| Year | Revenue |",
        "| 2025 | €1.2m |",
        "| 2026 | €1.4m |",
        "```txt\nA line. Another line. ![literal](example.png)\n```",
        "Before",
        "![photo **alt**](image_0.png \"caption\")",
        "after.",
    ];
    let mut markers = std::collections::HashSet::new();
    for result in [a, b] {
        assert_eq!(result.text(), text);
        let mut paragraphs = Vec::new();
        for segment in result.segments {
            if let Some(marker) = segment.handle {
                assert!(markers.insert(marker));
                paragraphs.push(segment.text.trim().to_owned());
            }
        }
        assert_eq!(paragraphs, expected);
    }
    app.stop().await;
}

/// A preview can begin or end inside an image, even halfway through its filename.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cropped_search_and_find_excerpts_keep_image_markers_instead_of_filename_fragments() {
    use insight_core::tools::{FindArgs, FindInDocument, SearchArgs, SearchCollection, ToolState};
    use rig::tool::{Tool, ToolContext};

    let app = App::new().await;
    let namespace = app.collection("Figures").await;
    let images = "![](image_96.jpeg)\n\n".repeat(90);
    let text = format!("{images}needle\n\n{images}");
    app.known_file(namespace, "slides.pdf", b"slides", text_extraction(&text))
        .await;
    app.wait_for_pipeline_idle(namespace).await;
    let state = ToolState::new(&app.state, namespace.to_string(), Default::default());
    let search = SearchCollection::new(state.clone())
        .call(
            &mut ToolContext::new(),
            SearchArgs {
                query: "needle".into(),
                offset: None,
            },
        )
        .await
        .unwrap();
    let hit = &search.hits[0];
    let find = FindInDocument::new(state)
        .call(
            &mut ToolContext::new(),
            FindArgs {
                document: hit.source,
                query: "needle".into(),
                offset: None,
            },
        )
        .await
        .unwrap();
    for passage in [&hit.passage, &find.passages[0]] {
        let c = &passage.citation;
        assert_eq!(passage.text(), text[c.start_byte..c.end_byte]);
        let (quote, matched) = passage.quote().unwrap();
        assert_eq!(matched, "needle");
        assert_eq!(quote.start_byte, images.len());
        for part in &passage.segments {
            if !matches!(part.text.trim(), "" | "needle") {
                assert_eq!(part.image.as_deref(), Some("image_96.jpeg"));
                assert!(part.handle.is_some());
            }
        }
    }
    app.stop().await;
}

/// A frequent keyword must not multiply the size of the model's search result.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn frequent_keyword_returns_one_bounded_preview() {
    use insight_core::tools::{SearchArgs, SearchCollection, ToolState};
    use rig::tool::{Tool, ToolContext};
    let app = App::new().await;
    let namespace = app.collection("Minutes").await;
    let text = "The board approved the tender on Monday.\n".repeat(10_000);
    app.known_file(namespace, "minutes.txt", b"meeting", text_extraction(&text))
        .await;
    app.wait_for_pipeline_idle(namespace).await;
    let search = SearchCollection::new(ToolState::new(
        &app.state,
        namespace.to_string(),
        Default::default(),
    ));
    let result = search
        .call(
            &mut ToolContext::new(),
            SearchArgs {
                query: "tender".into(),
                offset: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(result.hits.len(), 1);
    assert_eq!(result.hits[0].match_count, 10_000);
    let size = serde_json::to_vec(&result).unwrap().len();
    assert!(
        size < 3_000,
        "one bounded preview, not one per match: {size} bytes"
    );
    assert_eq!(result.hits[0].passage.quote().unwrap().1, "tender");
    app.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn find_pages_the_same_keyword_matches_as_search_in_reading_order() {
    use insight_core::tools::{BrowseArgs, BrowseCollection, FindArgs, FindInDocument, ToolState};
    use rig::tool::{Tool, ToolContext};
    let app = App::new().await;
    let namespace = app.collection("Find").await;
    let text = format!("{}Café", "東京 café. Tea. ".repeat(10));
    let file = app
        .known_file(namespace, "find.txt", b"find", text_extraction(&text))
        .await;
    app.known_file(namespace, "other.txt", b"other", text_extraction("cafe"))
        .await;
    let search = app.wait_for_hits(namespace, "cafe", 2).await;
    let hit = search.hits.iter().find(|hit| hit.file_id == file).unwrap();
    let revision = hit.revision.clone();
    let state = ToolState::new(&app.state, namespace.to_string(), Default::default());
    let list = BrowseCollection::new(state.clone())
        .call(&mut ToolContext::new(), BrowseArgs::default())
        .await
        .unwrap();
    let source = list.sources[list.page.files.iter().position(|f| f.id == file).unwrap()];
    let find = FindInDocument::new(state);
    let page = async |offset| {
        find.call(
            &mut ToolContext::new(),
            FindArgs {
                document: source,
                query: "cafe".into(),
                offset,
            },
        )
        .await
        .unwrap()
    };
    let first = page(None).await;
    assert_eq!(first.passages.len(), 10);
    assert_eq!(first.next_offset, Some(10));
    let last = page(first.next_offset).await;
    assert_eq!(last.passages.len(), 1);
    assert_eq!(last.next_offset, None);
    let mut handles = std::collections::BTreeSet::new();
    assert_eq!(first.passages.len() + last.passages.len(), hit.match_count);
    assert!(!first.partially_indexed);
    assert_eq!(first.coverage.evidence, SearchState::Ready);
    let mut expected = text.match_indices("café").chain(text.match_indices("Café"));
    for result in first.passages.iter().chain(&last.passages) {
        for handle in result.segments.iter().filter_map(|s| s.handle.as_ref()) {
            assert!(handles.insert(handle));
        }
        let (start, spelling) = expected.next().unwrap();
        let (quote, actual) = result.quote().unwrap();
        assert_eq!(actual, spelling);
        assert_eq!(quote.start_byte, start);
        assert_eq!(quote.end_byte, start + spelling.len());
        assert_eq!(quote.revision, revision);
        assert_eq!(quote.file_id, file);
    }
    assert!(expected.next().is_none());
    assert!(page(Some(11)).await.passages.is_empty());
    assert!(matches!(
        app.research().find(namespace, &file, "", 0).await,
        Err(ResearchError::EmptyQuery)
    ));
    app.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn find_uses_search_matching_and_cites_the_original_spelling() {
    let app = App::new().await;
    let namespace = app.collection("Keywords").await;
    let text = "Préface. Investigation of the state-of-the-art system.";
    let file = app
        .known_file(namespace, "note.txt", b"keywords", text_extraction(text))
        .await;
    app.wait_for_pipeline_idle(namespace).await;
    for (query, expected) in [
        ("investig", "Investig"),
        ("investigatoin", "Investigation"),
        ("\"state of the art\"", "state-of-the-art"),
    ] {
        let search = app.search(namespace, query, 10).await;
        let found = app
            .research()
            .find(namespace, &file, query, 0)
            .await
            .unwrap();
        let (quote, matched) = found.passages[0].quote().unwrap();
        assert_eq!(found.passages.len(), search.hits[0].match_count);
        assert_eq!(matched, expected, "{query}");
        assert_eq!(&text[quote.start_byte..quote.end_byte], expected);
        assert_eq!(search.hits[0].passage.quote().unwrap().0, quote);
    }
    app.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_browse_matches_filenames() {
    let app = App::new().await;
    let namespace = app.collection("Names").await;
    let file = app
        .known_file(
            namespace,
            "quarterly.txt",
            b"original",
            text_extraction("Budget summary"),
        )
        .await;
    app.wait_for_pipeline_idle(namespace).await;

    let research = app.research();
    let page = research
        .browse(namespace, "quarterly", 0, 10)
        .await
        .unwrap();
    assert_eq!(page.files[0].id, file);
    assert_eq!(
        app.search(namespace, "budget", 10).await.hits[0].file_id,
        file
    );
    assert_eq!(app.search(namespace, "quarterly", 10).await.total_hits, 0);
    let within = research
        .find(namespace, &file, "quarterly", 0)
        .await
        .unwrap();
    assert!(within.passages.is_empty());
    assert!(matches!(
        research.search(namespace, " ", 0, 10).await,
        Err(ResearchError::EmptyQuery)
    ));
    app.stop().await;
}

/// Repeated passages have distinct citations into the stored Markdown.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn repeated_passages_keep_distinct_utf8_citations() {
    let app = App::new().await;
    let namespace = app.collection("Repeated").await;
    let file_id = app.import_file(namespace, "unicode.pdf", UNICODE_PDF).await;
    let text = full_text(&app, namespace, &file_id).await;
    let extraction = app.extraction(namespace, &file_id).await;

    let ranges: Vec<_> = text
        .match_indices(UNICODE_PDF_REPEATED)
        .map(|(start_byte, unmatched)| ExtractionRange {
            start_byte,
            end_byte: start_byte + unmatched.len(),
        })
        .collect();
    assert_eq!(ranges.len(), 3);
    let opened = app
        .research()
        .extraction(namespace, &file_id, Some(&extraction.revision), &ranges)
        .await
        .unwrap();
    assert_eq!(opened.markdown, text);

    app.stop().await;
}

/// A file past milli's per-field position limit is marked partial, yet its
/// whole text is retained and the tail is readable.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn full_text_tail_is_readable_beyond_the_index() {
    let app = App::new().await;
    let namespace = app.collection("Long").await;
    let text = format!("{}tailmarker at the very end", "word ".repeat(66_000));
    let file_id = app
        .known_file(
            namespace,
            "long.txt",
            b"an original whose text is synthetic",
            text_extraction(&text),
        )
        .await;
    // Early content is indexed and the file is marked partial.
    let response = app.wait_for_hits(namespace, "word", 1).await;
    assert!(
        response.hits[0].partially_indexed,
        "the tail is outside milli's coverage"
    );
    let extraction = app.extraction(namespace, &file_id).await;
    assert_eq!(extraction.markdown, text);
    let listing = app.files(namespace, false, 0, 10);
    assert_eq!(listing.files[0].partially_indexed, Some(true));

    // The indexed coverage really does end before the tail.
    assert!(
        app.search(namespace, "tailmarker", 10)
            .await
            .hits
            .is_empty(),
        "the tail is not in the search index"
    );

    let found = app
        .research()
        .find(namespace, &file_id, "TailMarker", 0)
        .await
        .unwrap();
    assert!(found.passages.is_empty());
    assert!(found.partially_indexed);
    assert_eq!(found.next_offset, None);

    // The full extraction and ranges are not constrained by passage size.
    let tail = text.find("tailmarker").unwrap();
    let cited = app
        .research()
        .extraction(
            namespace,
            &file_id,
            Some(&extraction.revision),
            &[
                ExtractionRange {
                    start_byte: 0,
                    end_byte: text.len(),
                },
                ExtractionRange {
                    start_byte: tail,
                    end_byte: tail + "tailmarker".len(),
                },
            ],
        )
        .await
        .unwrap();
    assert_eq!(cited.markdown, text);
    let tail_read = app
        .research()
        .read(namespace, &file_id, tail, 100)
        .await
        .unwrap();
    assert_eq!(tail_read.text(), "tailmarker at the very end");
    assert!(!tail_read.has_more_after, "this read reaches the end");
    assert_eq!(tail_read.citation.end_byte, text.len());
    assert!(tail_read.has_more_before);

    // A whole-file read is bounded, and says more follows.
    let head = app
        .research()
        .read(namespace, &file_id, 0, usize::MAX)
        .await
        .unwrap();
    assert_eq!(head.citation.end_byte, MAX_PASSAGE_BYTES);
    assert!(head.has_more_after);

    app.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reextraction_updates_reads_and_search_only_for_successful_files() {
    let app = App::new().await;
    let ns = app.collection("Re-extract").await;
    let note = app
        .known_file(ns, "note.txt", NOTE_TXT, text_extraction("garbled wording"))
        .await;
    let broken = app
        .known_file(
            ns,
            "broken.pdf",
            b"Not a PDF.",
            text_extraction("previous evidence"),
        )
        .await;
    let old = app.wait_for_hits(ns, "garbled", 1).await;
    let (quote, _) = old.hits[0].passage.quote().unwrap();
    let previous = app.extraction(ns, &broken).await.revision;

    app.state
        .pipeline
        .reextract_files(ns, vec![note.clone(), broken.clone()], Default::default())
        .await
        .unwrap();

    let live = app.research().read(ns, &note, 0, 100).await.unwrap();
    assert!(live.text().contains("second line"));
    assert_ne!(live.citation.revision, quote.revision);
    assert_eq!(
        open_quote(&app, ns, &quote).await.markdown,
        "garbled wording"
    );
    assert_eq!(app.extraction(ns, &broken).await.revision, previous);

    let indexed = app.wait_for_hits(ns, "second", 1).await;
    assert_eq!(indexed.hits[0].revision, live.citation.revision);
    assert_eq!(app.search(ns, "garbled", 10).await.total_hits, 0);
    let retained = app.wait_for_hits(ns, "previous", 1).await;
    assert_eq!(retained.hits[0].revision, previous);
    app.stop().await;
}

/// Historical citations still open exact Markdown, figures and originals, even
/// after a new selection and trash. Tools and search remain current and active only.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_citations_survive_selection_and_trash() {
    let app = App::new().await;
    let namespace = app.collection("Retained").await;
    let file_id = app
        .import_file(namespace, "resource.pdf", RESOURCE_PDF)
        .await;

    let response = app.wait_for_hits(namespace, "figure", 1).await;
    let (old_quote, _) = response.hits[0]
        .passage
        .quote()
        .expect("a body match has a quote");
    let old = app.extraction(namespace, &file_id).await;
    assert_eq!(old.figures.len(), 1);

    // With reconciliation stopped, discovery keeps the indexed revision while
    // direct reads already resolve the new selection.
    app.state.pipeline.unwatch(&namespace).await.unwrap();
    let storage = &app.state.storage;
    let new_revision = storage
        .publish_extraction(
            namespace,
            &file_id,
            text_extraction("replacement evidence for the reader"),
        )
        .await
        .unwrap();
    storage
        .select_extraction(namespace, &file_id, &new_revision)
        .await
        .unwrap();
    assert_ne!(old.revision, new_revision);
    let stale = app.search(namespace, "figure", 10).await;
    assert_eq!(stale.total_hits, 1, "the old revision is still indexed");
    assert_eq!(stale.hits[0].revision, old.revision);
    assert_eq!(stale.hits[0].passage, response.hits[0].passage);
    let found = app
        .research()
        .find(namespace, &file_id, "figure", 0)
        .await
        .unwrap();
    assert_eq!(found.passages.len(), stale.hits[0].match_count);
    assert_eq!(found.passages[0].citation.revision, old.revision);
    assert_eq!(
        full_text(&app, namespace, &file_id).await,
        "replacement evidence for the reader"
    );

    let opened = open_quote(&app, namespace, &old_quote).await;
    assert_eq!(opened.markdown, old.markdown);
    assert_eq!(opened.revision, old.revision);
    assert_eq!(
        opened.current_revision.as_deref(),
        Some(new_revision.as_str())
    );
    assert!(matches!(
        app.research().figure(namespace, &file_id, 0).await,
        Err(ResearchError::InvalidRange { .. })
    ));

    // A revision the file does not retain is refused, not applied to the
    // current text.
    assert!(matches!(
        app.research()
            .extraction(namespace, &file_id, Some("not-a-retained-root"), &[])
            .await,
        Err(ResearchError::ArtifactNotFound { .. })
    ));

    // Reconciliation indexes the replacement evidence.
    app.state.watch_namespace(namespace).await.unwrap();
    app.wait_for_pipeline_idle(namespace).await;
    let refreshed = app.wait_for_hits(namespace, "replacement", 1).await;
    assert_eq!(refreshed.hits[0].revision, new_revision);
    let found = app
        .research()
        .find(namespace, &file_id, "replacement", 0)
        .await
        .unwrap();
    assert_eq!(found.passages[0].citation.revision, new_revision);

    assert_eq!(
        refreshed.hits[0]
            .passage
            .quote()
            .expect("a body match has a quote")
            .0
            .revision,
        new_revision
    );

    let research = app.research();
    let before_trash = research
        .extraction_figure(namespace, &file_id, &old.revision, 0)
        .await
        .unwrap();
    app.state
        .pipeline
        .trash_file(namespace, &file_id)
        .await
        .unwrap();
    let opened = open_quote(&app, namespace, &old_quote).await;
    assert_eq!(opened.markdown, old.markdown);
    assert_eq!(
        opened.current_revision.as_deref(),
        Some(new_revision.as_str())
    );
    assert_eq!(opened.created_at, old.created_at);
    assert!(matches!(
        opened.file.membership,
        MembershipView::Trashed { .. }
    ));
    assert_eq!(
        research
            .extraction_figure(namespace, &file_id, &old.revision, 0)
            .await
            .unwrap(),
        before_trash,
    );
    let current = research
        .extraction(namespace, &file_id, Some(&new_revision), &[])
        .await
        .unwrap();
    assert_eq!(current.markdown, "replacement evidence for the reader");
    assert!(matches!(
        research.extraction(namespace, &file_id, None, &[]).await,
        Err(ResearchError::NotFound { .. })
    ));
    assert!(matches!(
        research.original(namespace, &file_id, None).await,
        Err(ResearchError::NotFound { .. })
    ));
    let mut original = research
        .original(namespace, &file_id, Some(&old.revision))
        .await
        .unwrap();
    assert_eq!(original.name, "resource.pdf");
    assert_eq!(original.len, RESOURCE_PDF.len() as u64);
    let mut bytes = Vec::new();
    original.reader.read_to_end(&mut bytes).await.unwrap();
    assert_eq!(bytes, RESOURCE_PDF);

    app.stop().await;
}

/// Ranges that are not a range of the evidence — past its end, inverted, or
/// inside a multi-byte character — are refused instead of sliced.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn invalid_ranges_are_refused() {
    let app = App::new().await;
    let namespace = app.collection("Ranges").await;
    let file_id = app.import_file(namespace, "note.txt", NOTE_TXT).await;
    // Multi-byte text so a byte offset can fall inside a character: `é` is two
    // bytes, so offset 1 is not a boundary.
    let revision = app
        .commit_text(namespace, &file_id, "éclat de preuve")
        .await;
    let text = full_text(&app, namespace, &file_id).await;
    assert_eq!(text, "éclat de preuve");
    let len = text.len();
    assert_eq!(
        text.chars().count(),
        len - 1,
        "one character in the text is two bytes"
    );

    let research = app.research();
    for (start_byte, end_byte) in [(0, len + 1), (5, 2), (1, 4), (0, 1), (0, 0)] {
        let ranges = [
            ExtractionRange {
                start_byte: 0,
                end_byte: 2,
            },
            ExtractionRange {
                start_byte,
                end_byte,
            },
        ];
        assert!(
            matches!(
                research
                    .extraction(namespace, &file_id, Some(&revision), &ranges)
                    .await,
                Err(ResearchError::InvalidRange { .. })
            ),
            "invalid range {start_byte}..{end_byte} in the list"
        );
    }
    assert!(matches!(
        research
            .extraction(
                namespace,
                &file_id,
                None,
                &[ExtractionRange {
                    start_byte: 0,
                    end_byte: 2
                }]
            )
            .await,
        Err(ResearchError::InvalidRange { .. })
    ));
    // A read starting past the end.
    assert!(matches!(
        app.research().read(namespace, &file_id, len + 1, 10).await,
        Err(ResearchError::InvalidRange { .. })
    ));
    // A read starting inside a multi-byte character.
    assert!(matches!(
        app.research().read(namespace, &file_id, 1, 10).await,
        Err(ResearchError::InvalidRange { .. })
    ));

    // A huge `max_bytes` is clamped to the largest window, not honoured.
    let bounded = app
        .research()
        .read(namespace, &file_id, 0, usize::MAX)
        .await
        .unwrap();
    assert_eq!(bounded.citation.start_byte, 0);
    assert_eq!(bounded.citation.end_byte, len);
    assert_eq!(bounded.text(), text);

    app.stop().await;
}

/// Trash updates the index before returning; restore reuses the extraction.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn trash_hides_a_file_from_discovery_and_direct_reads() {
    let app = App::new().await;
    let namespace = app.collection("Hidden").await;
    let file_id = app
        .import_file(namespace, "resource.pdf", RESOURCE_PDF)
        .await;
    let response = app.wait_for_hits(namespace, "figure", 1).await;
    let (quote, _) = response.hits[0].passage.quote().expect("a body match");
    let extraction = app.extraction(namespace, &file_id).await;
    assert_eq!(extraction.figures.len(), 1);

    app.state
        .pipeline
        .trash_file(namespace, &file_id)
        .await
        .unwrap();
    assert!(matches!(
        app.research().find(namespace, &file_id, "figure", 0).await,
        Err(ResearchError::NotFound { .. })
    ));
    assert_eq!(app.search(namespace, "figure", 10).await.total_hits, 0);
    assert!(matches!(
        app.research().figure(namespace, &file_id, 0).await,
        Err(ResearchError::NotFound { .. })
    ));
    assert!(matches!(
        app.research().read(namespace, &file_id, 0, 100).await,
        Err(ResearchError::NotFound { .. })
    ));
    assert_eq!(app.files(namespace, false, 0, 10).total, 0);
    let research = app.research().browse(namespace, "", 0, 10).await.unwrap();
    assert_eq!(research.total, 0);
    assert!(research.files.is_empty());

    app.state
        .pipeline
        .restore_file(namespace, &file_id)
        .await
        .unwrap();

    // Reading and figures are served from the unchanged result immediately.
    let (_, figure) = app.research().figure(namespace, &file_id, 0).await.unwrap();
    assert_eq!(figure.mime, "image/jpeg");
    let cited = open_quote(&app, namespace, &quote).await;
    assert_eq!(cited.revision, extraction.revision);
    let restored = app.wait_for_hits(namespace, "figure", 1).await;
    assert_eq!(restored.hits[0].revision, extraction.revision);

    app.stop().await;
}

/// Two collections that share an original stay scoped: search, citations and
/// figures only serve files of the collection they were asked about.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_collections_scope_citations_and_figure_access() {
    let app = App::new().await;
    let left = app.collection("Left").await;
    let right = app.collection("Right").await;

    let shared_path = app.path("resource.pdf", RESOURCE_PDF);
    for namespace in [left, right] {
        app.state
            .pipeline
            .import_files(namespace, vec![shared_path.clone()])
            .await
            .unwrap();
    }
    let shared = iroh_blobs::Hash::new(RESOURCE_PDF).to_hex();

    let left_only = app.import_file(left, "note.txt", NOTE_TXT).await;
    app.import_file(
        right,
        "beta.txt",
        b"unique beta marker in the right collection",
    )
    .await;

    // Search is scoped to one collection.
    app.wait_for_hits(left, "figure", 1).await;
    app.wait_for_hits(left, "second", 1).await;
    app.wait_for_hits(right, "beta", 1).await;
    assert!(
        app.search(left, "beta", 10).await.hits.is_empty(),
        "the right collection's file is not visible here"
    );
    assert!(
        app.search(right, "second", 10).await.hits.is_empty(),
        "the left collection's file is not visible here"
    );

    // Live figure reads resolve the main extraction in the requested collection.
    let extraction = app.extraction(left, &shared).await;
    let (_, figure) = app.research().figure(left, &shared, 0).await.unwrap();
    assert_eq!(figure.mime, "image/jpeg");
    // An occurrence the evidence does not have is an out-of-range request, not
    // content that is still arriving and not a verdict about the extraction.
    let missing = app
        .research()
        .figure(left, &shared, extraction.figures.len())
        .await
        .unwrap_err();
    assert!(
        matches!(missing, ResearchError::InvalidRange { .. }),
        "{missing}"
    );
    // Each collection's independently completed run has its own identity.
    let right_extraction = app.extraction(right, &shared).await;
    let (right_revision, same) = app.research().figure(right, &shared, 0).await.unwrap();
    assert_eq!(right_revision, right_extraction.revision);
    assert_eq!(same.bytes, figure.bytes);
    let research = app.research();
    for (collection, source) in [(right, &shared), (left, &left_only)] {
        assert!(matches!(
            research
                .extraction(collection, source, Some(&extraction.revision), &[])
                .await,
            Err(ResearchError::ArtifactNotFound { .. })
        ));
        assert!(matches!(
            research
                .extraction_figure(collection, source, &extraction.revision, 0)
                .await,
            Err(ResearchError::ArtifactNotFound { .. })
        ));
        assert!(matches!(
            research
                .original(collection, source, Some(&extraction.revision))
                .await,
            Err(ResearchError::ArtifactNotFound { .. })
        ));
    }
    // A file only in one collection is not reachable through the other.
    assert!(matches!(
        app.research().find(right, &left_only, "figure", 0).await,
        Err(ResearchError::NotFound { .. })
    ));
    assert!(matches!(
        app.research().figure(right, &left_only, 0).await,
        Err(ResearchError::NotFound { .. })
    ));

    // Trash in one collection hides it there and leaves the other readable.
    app.state.pipeline.trash_file(left, &shared).await.unwrap();
    assert!(matches!(
        app.research().figure(left, &shared, 0).await,
        Err(ResearchError::NotFound { .. })
    ));
    assert!(app.research().figure(right, &shared, 0).await.is_ok());
    assert!(app.search(left, "figure", 10).await.hits.is_empty());
    app.wait_for_hits(right, "figure", 1).await;

    app.stop().await;
}

/// Startup repairs the disposable index from stored evidence, without
/// extracting again, and clears rows with no remaining membership.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn startup_repairs_index_from_ready_evidence_and_removes_orphans() {
    let temp = tempfile::tempdir().unwrap();
    let app = App::at(temp.path()).await;
    let namespace = app.collection("Repair").await;
    let file_id = app.import_file(namespace, "text.pdf", TEXT_PDF).await;

    // A parser would produce different text from this PDF.
    let known = "known evidence that only storage holds";
    let revision = app.commit_text(namespace, &file_id, known).await;
    app.wait_for_pipeline_idle(namespace).await;
    assert!(app
        .state
        .search_index
        .delete_rows(namespace.to_string(), vec![file_id.clone()])
        .await
        .unwrap());

    // A row can outlive its membership even when the collection still exists.
    let other = app.collection("Still present").await;
    let extra = app.import_file(other, "extra.txt", b"extra evidence").await;
    app.wait_for_pipeline_idle(other).await;
    {
        let storage = &app.state.storage;
        let doc = storage.docs().open(other).await.unwrap().unwrap();
        doc.del(
            storage.docs().author_default().await.unwrap(),
            insight_core::storage::membership_key(&extra),
        )
        .await
        .unwrap();
        doc.close().await.unwrap();
    }
    assert!(app.maybe_head(other, &extra).await.is_none());
    assert_eq!(app.files(other, false, 0, 10).total, 1);

    // A row can also outlive the entire collection.
    let obsolete = app.collection("Removed from storage").await;
    app.import_file(obsolete, "obsolete.txt", b"obsolete evidence")
        .await;
    app.wait_for_hits(obsolete, "obsolete", 1).await;
    app.state.storage.remove_collection(obsolete).await.unwrap();
    let orphan = obsolete.to_string();
    assert!(!indexed_file_ids(app.state.search_index.reader(), &orphan)
        .unwrap()
        .is_empty());
    app.stop().await;

    let app = App::at(temp.path()).await;
    app.state.restore_configs_from_settings().await.unwrap();
    app.wait_for_pipeline_idle(namespace).await;
    app.wait_for_pipeline_idle(other).await;

    assert!(indexed_file_ids(app.state.search_index.reader(), &orphan)
        .unwrap()
        .is_empty());
    assert_eq!(app.files(other, false, 0, 10).total, 0);
    let repaired = app.search(namespace, "known", 10).await;
    assert_eq!(repaired.hits.len(), 1);
    assert_eq!(
        repaired.hits[0].revision, revision,
        "the repaired index names the published revision"
    );
    let (quote, _) = repaired.hits[0].passage.quote().expect("a body match");
    let cited = open_quote(&app, namespace, &quote).await;
    assert_eq!(&cited.markdown[quote.start_byte..quote.end_byte], "known");
    assert_eq!(full_text(&app, namespace, &file_id).await, known);
    assert_eq!(
        app.head(namespace, &file_id).await.selection.revision(),
        Some(revision.as_str()),
        "the selected extraction was not rewritten"
    );
    assert_eq!(
        app.original(namespace, &file_id).await,
        Some(TEXT_PDF.to_vec()),
        "the original is untouched"
    );

    app.stop().await;
}

/// Blank-query catalog windows keep a stable order and clamp past-end offsets.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn files_pagination_is_bounded_and_ordered() {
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
        let bytes = format!("file number {index} in the paging test");
        ids.push(app.import_file(namespace, name, bytes.as_bytes()).await);
    }
    app.wait_for_pipeline_idle(namespace).await;
    app.state
        .pipeline
        .trash_file(namespace, &ids[2])
        .await
        .unwrap();

    let first = app.files(namespace, false, 0, 2);
    assert_eq!(first.total, 4, "the trashed file is not listed");
    assert_eq!(first.files.len(), 2);
    assert_eq!(first.files[0].name.as_deref(), Some("alpha.txt"));
    assert_eq!(first.files[1].name.as_deref(), Some("bravo.txt"));

    let second = app.files(namespace, false, 2, 2);
    assert_eq!(second.total, 4);
    assert_eq!(
        second
            .files
            .iter()
            .map(|summary| summary.name.as_deref().unwrap())
            .collect::<Vec<_>>(),
        vec!["delta.txt", "echo.txt"],
        "the next page continues the order"
    );

    let last = app.files(namespace, false, 4, 2);
    assert_eq!(last.total, 4);
    assert_eq!(last.offset, 3, "a past-end offset starts at the last row");
    assert_eq!(last.files.len(), 1);
    assert_eq!(last.files[0].name.as_deref(), Some("echo.txt"));
    let zero_limit = app.files(namespace, false, 0, 0);
    assert_eq!(zero_limit.total, 4);
    assert!(zero_limit.files.is_empty());

    let trash = app.files(namespace, true, usize::MAX, 2);
    assert_eq!(trash.total, 1);
    assert_eq!(trash.offset, 0);
    assert_eq!(trash.files[0].name.as_deref(), Some("charlie.txt"));
    assert!(matches!(
        trash.files[0].membership,
        Some(MembershipView::Trashed { .. })
    ));

    app.stop().await;
}

/// Content a peer has not delivered yet is reported as waiting, never as empty
/// text or a missing file.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn waiting_states_describe_missing_content() {
    let app = App::new().await;
    let namespace = app.collection("Waiting").await;

    // A membership key whose record content has not arrived: the file is a
    // member, but nothing can yet be said about it.
    let unknown_membership = app
        .membership_without_content(namespace, "unreadable.pdf")
        .await;
    assert!(matches!(
        app.research().file(namespace, &unknown_membership).await,
        Err(ResearchError::WaitingForContent { file_id }) if file_id == unknown_membership
    ));

    // Starting observation includes existing members, even unnamed ones.
    app.state.watch_namespace(namespace).await.unwrap();
    app.wait_for_pipeline_idle(namespace).await;
    let files = app.files(namespace, false, 0, 10);
    assert_eq!(files.total, 1);
    let [summary] = files.files.as_slice() else {
        panic!("the known member is listed");
    };
    assert_eq!(summary.id, unknown_membership);
    assert_eq!(summary.name, None, "no name is invented");
    assert_eq!(summary.membership, None);
    assert_eq!(summary.imported_by, None);
    assert_eq!(summary.imported_at, None);
    assert!(matches!(summary.status, FileStatus::WaitingForContent));
    assert_eq!(summary.partially_indexed, None);
    assert_eq!(
        app.files(namespace, true, 0, 10).total,
        0,
        "a known entry whose membership is still arriving is not in Trash"
    );
    let read = app
        .research()
        .read(namespace, &unknown_membership, 0, 100)
        .await;
    assert!(
        matches!(&read, Err(ResearchError::WaitingForContent { .. })),
        "a missing download is waiting for content, not a missing file: {read:?}"
    );
    assert!(matches!(
        app.research()
            .extraction(namespace, &unknown_membership, None, &[])
            .await,
        Err(ResearchError::WaitingForContent { .. })
    ));
    assert!(matches!(
        app.research()
            .figure(namespace, &unknown_membership, 0)
            .await,
        Err(ResearchError::WaitingForContent { .. })
    ));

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
    let file_id = app
        .known_file(
            namespace,
            "unicode.txt",
            b"original bytes for the quote test",
            text_extraction(text),
        )
        .await;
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
        assert_eq!(hit.file_id, file_id, "{query:?}");
        let (quote, _) = hit
            .passage
            .quote()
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

        let opened = open_quote(&app, namespace, &quote).await;
        assert_eq!(opened.markdown, text);
        assert_eq!(opened.revision, quote.revision);
    }

    // A combining mark that normalization drops is not invented back into the
    // quote: the quote is the stored bytes of the matched word, and the
    // citation resolves to them.
    let combining = "Le cafe\u{301} est bon.";
    let combining_file = app
        .known_file(
            namespace,
            "combining.txt",
            b"original bytes with a decomposed accent",
            text_extraction(combining),
        )
        .await;
    let response = app.wait_for_hits(namespace, "café", 2).await;
    let hit = response
        .hits
        .iter()
        .find(|hit| hit.file_id == combining_file)
        .expect("the decomposed word matched");
    let (quote, _) = hit.passage.quote().expect("a body match");
    assert_eq!(&combining[quote.start_byte..quote.end_byte], "cafe");
    let opened = open_quote(&app, namespace, &quote).await;
    assert_eq!(opened.markdown, combining);
    assert_eq!(opened.file_id, combining_file);

    app.stop().await;
}

/// Catalog and selection records can arrive separately from the bytes they
/// describe. A waiting extraction does not make an already local original
/// unavailable, nor is the selection record's blob hash an extraction root.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cataloged_but_unavailable_extraction_leaves_original_openable() {
    use insight_core::storage::{extraction_key, selection_key};
    use iroh_blobs::Hash;

    let app = App::new().await;
    let namespace = app.collection("Partial download").await;
    let file_id = app.import_file(namespace, "note.txt", NOTE_TXT).await;
    let retained = app.extraction(namespace, &file_id).await;
    app.state
        .pipeline
        .trash_file(namespace, &file_id)
        .await
        .unwrap();

    let missing_root = Hash::new(b"extraction still arriving");
    let missing_revision = missing_root.to_hex();
    let storage = &app.state.storage;
    let doc = storage.docs().open(namespace).await.unwrap().unwrap();
    for (key, hash) in [
        (extraction_key(&file_id, &missing_revision), missing_root),
        (
            selection_key(&file_id),
            Hash::new(b"selection still arriving"),
        ),
    ] {
        doc.set_hash(
            storage.docs().author_default().await.unwrap(),
            key.into_bytes(),
            hash,
            32,
        )
        .await
        .unwrap();
    }
    doc.close().await.unwrap();

    let research = app.research();
    let opened = research
        .extraction(namespace, &file_id, Some(&retained.revision), &[])
        .await
        .unwrap();
    assert_eq!(opened.markdown, retained.markdown);
    assert_eq!(opened.current_revision, None);
    assert_eq!(
        research.file(namespace, &file_id).await.unwrap(),
        opened.file,
        "metadata is available even when the selection has not synced"
    );
    assert!(matches!(
        research
            .extraction(namespace, &file_id, Some(&missing_revision), &[])
            .await,
        Err(ResearchError::WaitingForContent { .. })
    ));
    assert!(matches!(
        research
            .extraction_figure(namespace, &file_id, &missing_revision, 0)
            .await,
        Err(ResearchError::WaitingForContent { .. })
    ));
    let mut original = research
        .original(namespace, &file_id, Some(&missing_revision))
        .await
        .unwrap();
    let mut bytes = Vec::new();
    original.reader.read_to_end(&mut bytes).await.unwrap();
    assert_eq!(bytes, NOTE_TXT);

    app.stop().await;
}
