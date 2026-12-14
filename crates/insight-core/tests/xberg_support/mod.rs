//! A whole app over one temporary data directory, shared by the local Xberg
//! document and research tests.
//!
//! Everything here goes through public operations: the app, storage, research
//! and the search catalog. The record helpers write entries through public iroh
//! interfaces to construct states a peer would deliver (a membership whose
//! content has not arrived); they are not test-only production APIs, and
//! nothing here mocks app code.

#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::time::Duration;

use insight_core::extraction::Extraction;
use insight_core::research::{DocumentExtraction, Research, SearchResponse};
use insight_core::search::{catalog_window, CatalogWindow};
use insight_core::storage::{doc_key, DocumentHead, DocumentRecord, Membership, ResultState};
use insight_core::{AppState, Config, ImportReport};
use iroh_blobs::Hash;
use iroh_docs::NamespaceId;
use tempfile::TempDir;

/// A digital one-page PDF whose text is `text.pdf`'s.
pub const TEXT_PDF: &[u8] = include_bytes!("../fixtures/text.pdf");
/// A one-page PDF with no text layer and no image.
pub const BLANK_PDF: &[u8] = include_bytes!("../fixtures/blank.pdf");
/// A one-page PDF whose text is followed by a JPEG.
pub const RESOURCE_PDF: &[u8] = include_bytes!("../fixtures/resource.pdf");
/// Three native-text pages of accented Latin, the same JPEG on pages 1 and 2,
/// and one sentence repeated at the end of every page.
pub const UNICODE_PDF: &[u8] = include_bytes!("../fixtures/unicode.pdf");
/// A plain text note.
pub const NOTE_TXT: &[u8] = include_bytes!("../fixtures/note.txt");

/// The sentence repeated on every page of [`UNICODE_PDF`].
pub const UNICODE_PDF_REPEATED: &str = "Repeated line: the café figures agree.";

/// How long a behavioral expectation may take to become observable.
pub const WAIT: Duration = Duration::from_secs(180);

/// A whole app over one data directory.
pub struct App {
    /// The app's state. Declared first so background tasks are cancelled and
    /// the storage is dropped before the temporary directory is removed.
    pub state: AppState,
    /// Paths inside the data directory.
    pub config: Config,
    /// The directory this app owns, when it created one.
    _temp: Option<TempDir>,
}

impl App {
    /// Open an app over a brand-new temporary directory.
    pub async fn new() -> Self {
        let temp = TempDir::new().unwrap();
        let mut app = Self::at(temp.path()).await;
        app._temp = Some(temp);
        app
    }

    /// Open an app over the given data directory, creating nothing but the
    /// directory layout the app requires.
    pub async fn at(data_dir: &Path) -> Self {
        let config = Config {
            data_dir: data_dir.to_path_buf(),
            iroh_dir: data_dir.join("iroh"),
            search_dir: data_dir.join("search"),
            conversations_dir: data_dir.join("conversations"),
            settings_file: data_dir.join("settings.json"),
        };
        config.ensure_dirs().unwrap();
        let (state, _events) = AppState::new(config.clone()).await.unwrap();
        Self {
            state,
            config,
            _temp: None,
        }
    }

    /// The data directory.
    pub fn data_dir(&self) -> &Path {
        &self.config.data_dir
    }

    /// Stop the app through its public shutdown, leaving its data directory as
    /// a restart would find it.
    ///
    /// [`AppState::shutdown`] joins every task that reads or writes storage and
    /// then closes the endpoint, docs engine, blob store and search index, so a
    /// test can open the same directory again immediately, in this process.
    pub async fn stop(self) {
        self.state.shutdown().await.unwrap();
    }

    /// Write `bytes` under `name` in the data directory and return its path.
    pub fn path(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.data_dir().join(name);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&path, bytes).unwrap();
        path
    }

    /// Create a collection and return its namespace.
    pub async fn collection(&self, name: &str) -> NamespaceId {
        self.state
            .storage
            .write()
            .await
            .create_collection(name)
            .await
            .unwrap()
            .0
    }

    /// The scoped research operations over this app's index and storage.
    pub fn research(&self) -> Research {
        self.state.research()
    }

    /// One document's head; panics when the collection does not record it.
    pub async fn head(&self, namespace: NamespaceId, document_id: &str) -> DocumentHead {
        self.state
            .storage
            .read()
            .await
            .document_head(namespace, document_id)
            .await
            .unwrap()
            .unwrap_or_else(|| panic!("collection {namespace} does not record {document_id}"))
    }

    /// A document's head, when the collection records it.
    pub async fn maybe_head(
        &self,
        namespace: NamespaceId,
        document_id: &str,
    ) -> Option<DocumentHead> {
        self.state
            .storage
            .read()
            .await
            .document_head(namespace, document_id)
            .await
            .unwrap()
    }

    /// The document's original bytes, when it is an active member and they are
    /// local.
    pub async fn original(&self, namespace: NamespaceId, document_id: &str) -> Option<Vec<u8>> {
        self.state
            .storage
            .read()
            .await
            .original(namespace, document_id)
            .await
            .unwrap()
    }

    /// Wait until the document's extraction has an outcome.
    pub async fn wait_for_result(&self, namespace: NamespaceId, document_id: &str) -> ResultState {
        let deadline = tokio::time::Instant::now() + WAIT;
        loop {
            let result = self.head(namespace, document_id).await.result;
            if !matches!(result, ResultState::Pending) {
                return result;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "document {document_id} never published an extraction result"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    /// Wait for a ready result and return it.
    ///
    /// An explicit retry replaces a recorded failure, so this waits for the
    /// ready result rather than for the first outcome that is not pending.
    pub async fn wait_for_ready(&self, namespace: NamespaceId, document_id: &str) -> ResultState {
        let deadline = tokio::time::Instant::now() + WAIT;
        loop {
            let result = self.head(namespace, document_id).await.result;
            if matches!(result, ResultState::Ready { .. }) {
                return result;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "document {document_id} never became ready; last result {result:?}"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    /// A document's reader projection.
    pub async fn extraction(
        &self,
        namespace: NamespaceId,
        document_id: &str,
    ) -> DocumentExtraction {
        self.research()
            .extraction(namespace, document_id, None, &[])
            .await
            .unwrap()
    }

    /// One blank-query window of the desktop document catalog.
    pub fn documents(
        &self,
        namespace: NamespaceId,
        include_trashed: bool,
        offset: usize,
        limit: usize,
    ) -> CatalogWindow {
        catalog_window(
            self.state.index_worker.index().unwrap(),
            &namespace.to_string(),
            include_trashed,
            "",
            offset,
            limit,
            None,
        )
        .unwrap()
    }

    /// Wait for already-issued work to settle without rebuilding the catalog.
    pub async fn wait_for_pipeline_idle(&self, namespace: NamespaceId) {
        let collection = namespace.to_string();
        tokio::time::timeout(WAIT, async {
            let mut poll = tokio::time::interval(Duration::from_millis(25));
            loop {
                poll.tick().await;
                if self
                    .state
                    .pipeline
                    .get_progress(&collection)
                    .await
                    .is_none_or(|progress| !progress.is_active())
                {
                    return;
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("pipeline did not go idle for {collection}"));
    }

    /// Import files through the pipeline and return the per-file report.
    pub async fn import(&self, namespace: NamespaceId, paths: Vec<PathBuf>) -> ImportReport {
        self.state.pipeline.import_files(namespace, paths).await
    }

    /// Import one file through the pipeline and return its document id.
    pub async fn import_file(&self, namespace: NamespaceId, name: &str, bytes: &[u8]) -> String {
        let path = self.path(name, bytes);
        let report = self.import(namespace, vec![path]).await;
        assert!(
            report.failed.is_empty(),
            "{name} was not accepted: {:?}",
            report.failed
        );
        assert_eq!(report.imported.len(), 1);
        report.imported[0].document_id.clone()
    }

    /// Import one file, wait for its extraction, and return its document id.
    pub async fn import_ready(&self, namespace: NamespaceId, name: &str, bytes: &[u8]) -> String {
        let document_id = self.import_file(namespace, name, bytes).await;
        self.wait_for_ready(namespace, &document_id).await;
        document_id
    }

    /// Import an original and publish a known extraction for it.
    ///
    /// Nothing is extracted: the caller's fixture states the exact text,
    /// ranges and figures it expects, and the import publishes them as the
    /// document's extraction artifact. `Storage::publish_import` is a public
    /// operation, not a test-only API.
    pub async fn known_document(
        &self,
        namespace: NamespaceId,
        name: &str,
        original: &[u8],
        extraction: Extraction,
    ) -> String {
        let path = self.path(name, original);
        let outcome = {
            let storage = self.state.storage.read().await;
            let prepared = storage.prepare_import(namespace, &path).await.unwrap();
            assert!(!prepared.duplicate, "{name} was already a member");
            storage
                .publish_import(namespace, prepared, extraction)
                .await
                .unwrap()
        };
        assert!(!outcome.duplicate, "{name}'s extraction was not published");
        self.state
            .pipeline
            .select_extraction(
                namespace,
                &outcome.document.id,
                outcome.document.revision().unwrap(),
            )
            .await
            .unwrap();
        outcome.document.id
    }

    /// Publish known text as a document's extraction and select it, returning
    /// the artifact root a citation must name.
    pub async fn commit_text(
        &self,
        namespace: NamespaceId,
        document_id: &str,
        text: &str,
    ) -> String {
        let root = self
            .state
            .storage
            .read()
            .await
            .publish_extraction(namespace, document_id, text_extraction(text))
            .await
            .unwrap();
        self.state
            .pipeline
            .select_extraction(namespace, document_id, &root)
            .await
            .unwrap();
        root
    }

    /// Search once, without waiting.
    pub async fn search(
        &self,
        namespace: NamespaceId,
        query: &str,
        limit: usize,
    ) -> SearchResponse {
        self.research()
            .search(namespace, query, limit)
            .await
            .unwrap()
    }

    /// Wait until a search returns exactly `expected` hits.
    pub async fn wait_for_hits(
        &self,
        namespace: NamespaceId,
        query: &str,
        expected: usize,
    ) -> SearchResponse {
        let deadline = tokio::time::Instant::now() + WAIT;
        loop {
            let response = self.search(namespace, query, 10).await;
            if response.hits.len() == expected {
                return response;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "search {query:?} never returned {expected} hit(s); last response had {}: {:?}",
                response.hits.len(),
                response
                    .hits
                    .iter()
                    .map(|hit| hit.document_name.as_str())
                    .collect::<Vec<_>>()
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    /// The complete evidence text of a ready document, read through the
    /// research operation.
    pub async fn full_text(&self, namespace: NamespaceId, document_id: &str) -> String {
        let passage = self
            .research()
            .read(namespace, document_id, None, 0, usize::MAX)
            .await
            .unwrap();
        assert!(
            !passage.has_more_after || passage.total_bytes > passage.citation.end_byte,
            "a complete read of {document_id} was cut short"
        );
        passage.text()
    }

    // ------------------------------------------------------------------
    // Records a peer delivers, written through public iroh interfaces
    // ------------------------------------------------------------------

    /// Open a replica of the collection.
    async fn open_replica(&self, namespace: NamespaceId) -> iroh_docs::api::Doc {
        self.state
            .storage
            .read()
            .await
            .docs()
            .open(namespace)
            .await
            .unwrap()
            .expect("collection exists")
    }

    /// A document whose membership entry arrived but whose record content has
    /// not.
    ///
    /// The `doc/` key is known, so the document is a member, but nothing can be
    /// said about its name or membership until the content arrives.
    pub async fn membership_without_content(&self, namespace: NamespaceId, name: &str) -> String {
        let original = format!("original bytes for {name}");
        let record = DocumentRecord {
            name: name.to_string(),
            imported_by: self.state.storage.read().await.author_id(),
            imported_at: chrono::Utc::now().to_rfc3339(),
            membership: Membership::Active,
        };
        let record_bytes = serde_json::to_vec(&record).unwrap();
        let document_id = Hash::new(original.as_bytes()).to_hex();
        let missing_hash = Hash::new(&record_bytes);
        let document = self.open_replica(namespace).await;
        document
            .set_hash(
                self.state.storage.read().await.author_id(),
                doc_key(&document_id).into_bytes(),
                missing_hash,
                record_bytes.len() as u64,
            )
            .await
            .unwrap();
        document.close().await.unwrap();
        document_id
    }
}

/// Evidence for known text with no figures or diagnostics.
pub fn text_extraction(text: &str) -> Extraction {
    Extraction {
        parser: Default::default(),
        mime: "text/plain".to_string(),
        text: text.to_string(),
        figures: Vec::new(),
        diagnostics: Default::default(),
    }
}
