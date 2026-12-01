//! Collection documents: import, duplicates, originals, figures, trash and
//! restore, and what a reader is told about blank, corrupt and partial
//! documents.
//!
//! Everything here goes through the app's public operations — [`AppState`],
//! [`Storage`] and [`Research`] — and asserts what a caller observes: the
//! per-file import outcomes, the bytes of the original, the evidence a citation
//! resolves to, and the statuses a listing reports.

use std::time::Duration;

use iroh_docs::NamespaceId;
use insight_core::research::DocumentStatus;
use insight_core::storage::{DocumentHead, ResultState};
use insight_core::{extraction::FailureKind, AppState, Config, Research};
use tempfile::TempDir;

const TEXT_PDF: &[u8] = include_bytes!("fixtures/text.pdf");
const BLANK_PDF: &[u8] = include_bytes!("fixtures/blank.pdf");
const RESOURCE_PDF: &[u8] = include_bytes!("fixtures/resource.pdf");
const MIXED_PDF: &[u8] = include_bytes!("fixtures/mixed.pdf");
const NOTE_TXT: &[u8] = include_bytes!("fixtures/note.txt");

const WAIT: Duration = Duration::from_secs(180);

/// A whole app over one temporary data directory.
struct App {
    _temp: TempDir,
    config: Config,
    state: AppState,
}

impl App {
    async fn open(temp: TempDir) -> Self {
        let config = Config {
            data_dir: temp.path().to_path_buf(),
            iroh_dir: temp.path().join("iroh"),
            search_dir: temp.path().join("search"),
            conversations_dir: temp.path().join("conversations"),
            settings_file: temp.path().join("settings.json"),
        };
        config.ensure_dirs().unwrap();
        let (state, _events) = AppState::new(config.clone()).await.unwrap();
        Self {
            _temp: temp,
            config,
            state,
        }
    }

    async fn new() -> Self {
        Self::open(tempfile::tempdir().unwrap()).await
    }

    fn path(&self, name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let path = self._temp.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }

    async fn collection(&self, name: &str) -> NamespaceId {
        self.state
            .storage
            .write()
            .await
            .create_collection(name)
            .await
            .unwrap()
            .0
    }

    fn research(&self) -> Research {
        self.state.research()
    }

    async fn head(&self, namespace: NamespaceId, document_id: &str) -> DocumentHead {
        self.state
            .storage
            .read()
            .await
            .document_head(namespace, document_id)
            .await
            .unwrap()
            .expect("the collection records this document")
    }

    /// Wait until the document's extraction has an outcome.
    async fn wait_for_result(&self, namespace: NamespaceId, document_id: &str) -> ResultState {
        tokio::time::timeout(WAIT, async {
            loop {
                let head = self.head(namespace, document_id).await;
                if !matches!(head.result, ResultState::Pending) {
                    return head.result;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("extraction never published a result")
    }

    async fn outline(
        &self,
        namespace: NamespaceId,
        document_id: &str,
    ) -> insight_core::DocumentOutline {
        self.research()
            .outline(namespace, document_id)
            .await
            .unwrap()
    }
}

/// An import stores the original, extracts it, and the same bytes imported
/// again report the existing member.
#[tokio::test(flavor = "multi_thread")]
async fn import_extract_and_duplicate() {
    let app = App::new().await;
    let namespace = app.collection("Documents").await;
    let path = app.path("text.pdf", TEXT_PDF);

    let report = app
        .state
        .pipeline
        .import_files(namespace, vec![path.clone()])
        .await;
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    let imported = &report.imported[0];
    assert!(!imported.duplicate);
    let document_id = imported.document_id.clone();

    let result = app.wait_for_result(namespace, &document_id).await;
    let ResultState::Ready { mime, units, .. } = result else {
        panic!("expected a ready result, got {result:?}");
    };
    assert_eq!(mime, "application/pdf");
    assert_eq!(units.map(|units| units.total), Some(1));

    // The original is byte-identical to what was imported.
    assert_eq!(
        app.state
            .storage
            .read()
            .await
            .original(namespace, &document_id)
            .await
            .unwrap(),
        Some(TEXT_PDF.to_vec())
    );

    let duplicate = app.state.pipeline.import_files(namespace, vec![path]).await;
    assert!(duplicate.failed.is_empty());
    assert!(duplicate.imported[0].duplicate);
    assert_eq!(duplicate.imported[0].document_id, document_id);

    let page = app.research().documents(namespace, false, 0, 10).await.unwrap();
    assert_eq!(page.total, 1, "identical bytes are one member");
    assert_eq!(page.documents[0].name.as_deref(), Some("text.pdf"));
    assert!(matches!(
        page.documents[0].status,
        DocumentStatus::Ready { .. }
    ));
}

/// A blank document is a successful extraction with no invented text, a corrupt
/// one is a visible failure, and a mixed document keeps both its native text
/// and its OCR diagnostics.
#[tokio::test(flavor = "multi_thread")]
async fn blank_corrupt_and_partial_documents() {
    let app = App::new().await;
    let namespace = app.collection("Outcomes").await;

    let report = app
        .state
        .pipeline
        .import_files(
            namespace,
            vec![
                app.path("blank.pdf", BLANK_PDF),
                app.path("broken.pdf", b"this is not a document"),
                app.path("mixed.pdf", MIXED_PDF),
            ],
        )
        .await;
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    let by_name = |name: &str| {
        report
            .imported
            .iter()
            .find(|import| {
                import
                    .path
                    .file_name()
                    .map(|file_name| file_name.to_string_lossy() == name)
                    .unwrap_or_default()
            })
            .unwrap_or_else(|| panic!("{name} was not imported"))
            .document_id
            .clone()
    };

    let blank = by_name("blank.pdf");
    assert!(matches!(
        app.wait_for_result(namespace, &blank).await,
        ResultState::Ready { .. }
    ));
    let outline = app.outline(namespace, &blank).await;
    assert_eq!(outline.text_bytes, 0, "no text was invented");
    assert_eq!(outline.locations.len(), 1, "the blank page still counts");
    let passage = app
        .research()
        .read(namespace, &blank, None, 0, 1_000)
        .await
        .unwrap();
    assert_eq!(passage.text(), "");
    assert!(passage.labels.is_empty(), "an empty range covers nothing");

    let broken = by_name("broken.pdf");
    let ResultState::Failed { kind, message, .. } = app.wait_for_result(namespace, &broken).await
    else {
        panic!("unreadable bytes must publish a failure");
    };
    assert_eq!(kind, FailureKind::Corrupt);
    assert!(!message.is_empty());
    // The original stays openable even though its extraction failed.
    assert_eq!(
        app.state
            .storage
            .read()
            .await
            .original(namespace, &broken)
            .await
            .unwrap(),
        Some(b"this is not a document".to_vec())
    );
    let err = app
        .research()
        .read(namespace, &broken, None, 0, 100)
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("could not be extracted")
            || err.to_string().contains("extraction failed"),
        "{err}"
    );

    let mixed = by_name("mixed.pdf");
    assert!(matches!(
        app.wait_for_result(namespace, &mixed).await,
        ResultState::Ready { .. }
    ));
    let outline = app.outline(namespace, &mixed).await;
    assert_eq!(
        outline.diagnostics.method,
        Some(insight_core::Method::Mixed),
        "native text on one page and OCR on the other is reported as mixed"
    );
    assert_eq!(outline.units.map(|units| units.total), Some(2));
    assert_eq!(outline.locations.len(), 2);
}

/// A plain text file has no invented page, and its text is citable.
#[tokio::test(flavor = "multi_thread")]
async fn plain_text_has_no_page_and_is_citable() {
    let app = App::new().await;
    let namespace = app.collection("Notes").await;
    let report = app
        .state
        .pipeline
        .import_files(namespace, vec![app.path("note.txt", NOTE_TXT)])
        .await;
    let document_id = report.imported[0].document_id.clone();
    assert!(matches!(
        app.wait_for_result(namespace, &document_id).await,
        ResultState::Ready { .. }
    ));

    let outline = app.outline(namespace, &document_id).await;
    assert!(outline.units.is_none(), "a text file has no pages");
    assert!(outline.locations.is_empty());

    let found = app
        .research()
        .find(namespace, &document_id, "second line", 5, 40)
        .await
        .unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].quote(), "second line");
    assert!(
        found[0].labels.is_empty(),
        "an unmapped passage is still citable by document and excerpt"
    );
}

/// A figure is addressed by document, revision and occurrence, and the original
/// with it.
#[tokio::test(flavor = "multi_thread")]
async fn figures_are_read_by_occurrence() {
    let app = App::new().await;
    let namespace = app.collection("Figures").await;
    let report = app
        .state
        .pipeline
        .import_files(namespace, vec![app.path("resource.pdf", RESOURCE_PDF)])
        .await;
    let document_id = report.imported[0].document_id.clone();
    app.wait_for_result(namespace, &document_id).await;

    let outline = app.outline(namespace, &document_id).await;
    assert_eq!(outline.figures.len(), 1);
    assert_eq!(outline.figures[0].occurrence, 0);
    assert_eq!(outline.figures[0].mime, "image/jpeg");
    assert_eq!(outline.figures[0].unit, Some(1));

    let figure = app
        .research()
        .figure(namespace, &document_id, &outline.revision, 0)
        .await
        .unwrap();
    assert_eq!(figure.mime, "image/jpeg");
    assert!(figure.bytes.starts_with(&[0xff, 0xd8, 0xff]));
    assert!(
        RESOURCE_PDF
            .windows(figure.bytes.len())
            .any(|window| window == figure.bytes),
        "the figure is the source's encoded image"
    );

    // The occurrence is bounded, and a stale revision is refused.
    assert!(app
        .research()
        .figure(namespace, &document_id, &outline.revision, 1)
        .await
        .is_err());
    assert!(app
        .research()
        .figure(namespace, &document_id, "stale-revision", 0)
        .await
        .is_err());

    let passage = app
        .research()
        .read(namespace, &document_id, None, 0, 500)
        .await
        .unwrap();
    assert_eq!(
        passage.figures.len(),
        1,
        "a passage on the figure's unit carries its handle"
    );
}

/// Trash hides the document from listing, search and reading immediately;
/// restore exposes the same evidence without extracting anything.
#[tokio::test(flavor = "multi_thread")]
async fn trash_and_restore_are_reversible_without_extraction() {
    let app = App::new().await;
    let namespace = app.collection("Reversible").await;
    let report = app
        .state
        .pipeline
        .import_files(namespace, vec![app.path("text.pdf", TEXT_PDF)])
        .await;
    let document_id = report.imported[0].document_id.clone();
    let ready = app.wait_for_result(namespace, &document_id).await;
    let revision = app.outline(namespace, &document_id).await.revision;

    app.state
        .pipeline
        .trash_document(namespace, &document_id)
        .await
        .unwrap();

    let page = app.research().documents(namespace, false, 0, 10).await.unwrap();
    assert_eq!(page.total, 0, "a trashed document is not listed");
    let trashed = app.research().documents(namespace, true, 0, 10).await.unwrap();
    assert_eq!(trashed.total, 1);
    assert!(!trashed.documents[0].is_active());
    assert!(app
        .research()
        .read(namespace, &document_id, None, 0, 100)
        .await
        .is_err());
    assert!(app
        .research()
        .figure(namespace, &document_id, &revision, 0)
        .await
        .is_err());

    app.state
        .pipeline
        .restore_document(namespace, &document_id)
        .await
        .unwrap();

    assert_eq!(
        app.head(namespace, &document_id).await.result,
        ready,
        "restore exposes the same result"
    );
    assert_eq!(app.outline(namespace, &document_id).await.revision, revision);
    let page = app.research().documents(namespace, false, 0, 10).await.unwrap();
    assert_eq!(page.total, 1);
}

/// An import interrupted after membership is finished by the next startup from
/// the same directory, without a job database.
#[tokio::test(flavor = "multi_thread")]
async fn interrupted_import_is_finished_on_reopen() {
    let temp = tempfile::tempdir().unwrap();
    let document_id = {
        let app = App::open(temp).await;
        let namespace = app.collection("Interrupted").await;
        let path = app.path("text.pdf", TEXT_PDF);

        // Membership only: the importer never gets to extract.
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
            app.head(namespace, &outcome.document.id).await.result,
            ResultState::Pending,
            "the file is accepted before its extraction"
        );

        // Persist the collection id the reopened app should find.
        std::fs::write(temp.path().join("collection.id"), namespace.to_string()).unwrap();
        outcome.document.id
    };

    // Give the dropped endpoint a moment to release its sockets.
    tokio::time::sleep(Duration::from_millis(200)).await;

    let app = App::open(temp).await;
    let namespace: NamespaceId = std::fs::read_to_string(app._temp.path().join("collection.id"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    app.state.restore_configs_from_settings().await.unwrap();

    let result = app.wait_for_result(namespace, &document_id).await;
    assert!(
        matches!(result, ResultState::Ready { .. }),
        "the reopened app finished the import: {result:?}"
    );
    assert_eq!(
        app.state
            .storage
            .read()
            .await
            .original(namespace, &document_id)
            .await
            .unwrap(),
        Some(TEXT_PDF.to_vec())
    );
    let _ = app.config;
}

/// An extraction that finishes after the document was trashed cannot make it
/// active again.
#[tokio::test(flavor = "multi_thread")]
async fn an_extraction_finishing_after_trash_cannot_reactivate() {
    let app = App::new().await;
    let namespace = app.collection("Race").await;
    let path = app.path("text.pdf", TEXT_PDF);

    // Membership first, then trash it, then let extraction run.
    let outcome = app
        .state
        .storage
        .read()
        .await
        .import_original(namespace, &path)
        .await
        .unwrap();
    let document_id = outcome.document.id.clone();
    app.state
        .pipeline
        .trash_document(namespace, &document_id)
        .await
        .unwrap();

    // A worker that had already read the source commits its result now.
    app.state
        .storage
        .read()
        .await
        .commit_extraction(
            namespace,
            &document_id,
            insight_core::Extraction {
                mime: "application/pdf".into(),
                text: "late evidence".into(),
                units: None,
                locations: Vec::new(),
                figures: Vec::new(),
                diagnostics: Default::default(),
            },
        )
        .await
        .unwrap();

    let head = app.head(namespace, &document_id).await;
    assert!(!head.is_active(), "a late result must not reactivate");
    assert!(matches!(head.result, ResultState::Ready { .. }));
    let page = app.research().documents(namespace, false, 0, 10).await.unwrap();
    assert_eq!(page.total, 0);
    assert!(app
        .research()
        .search(namespace, "late", 10)
        .await
        .unwrap()
        .hits
        .is_empty());
}

/// An import larger than the build's limit reports a per-file outcome instead
/// of a truncated success.
#[tokio::test(flavor = "multi_thread")]
async fn oversized_files_are_rejected_before_they_are_read() {
    let app = App::new().await;
    let namespace = app.collection("Limits").await;
    let path = app._temp.path().join("huge.bin");
    let limit = insight_core::extraction::MAX_ORIGINAL_BYTES;
    let file = std::fs::File::create(&path).unwrap();
    file.set_len(limit + 1).unwrap();
    drop(file);

    let report = app.state.pipeline.import_files(namespace, vec![path]).await;
    assert!(report.imported.is_empty());
    assert_eq!(report.failed.len(), 1);
    assert!(
        report.failed[0].message.contains("larger than the"),
        "{}",
        report.failed[0].message
    );
    assert_eq!(
        app.research()
            .documents(namespace, true, 0, 10)
            .await
            .unwrap()
            .total,
        0
    );
}
