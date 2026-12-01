//! A whole app over one temporary data directory, shared by the local Xberg
//! document and research tests.
//!
//! Everything here goes through public operations: [`AppState`], [`Storage`]
//! and [`Research`]. The record helpers write entries through public iroh
//! interfaces to construct states a peer would deliver (a membership whose
//! content has not arrived, a result whose evidence is still downloading, a
//! document imported by another author); they are not test-only production
//! APIs, and nothing here mocks app code.
//!
//! The fixture bytes are the ones the extractor tests use: a digital PDF, a
//! blank page, a page with an embedded JPEG, a native/scan mix, a scan, a PNG,
//! a plain text note, minimal Office packages and the multi-byte three-page and
//! three-slide documents.

#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::time::Duration;

use insight_core::extraction::Extraction;
use insight_core::research::{DocumentOutline, DocumentPage, Research, SearchResponse};
use insight_core::storage::{
    blob_key, doc_key, result_key, DocumentHead, DocumentRecord, Membership, ResultRecord,
    ResultState,
};
use insight_core::{AppState, Config, ImportReport};
use iroh_blobs::Hash;
use iroh_docs::{AuthorId, NamespaceId};
use tempfile::TempDir;

/// A digital one-page PDF whose text is `text.pdf`'s.
pub const TEXT_PDF: &[u8] = include_bytes!("../fixtures/text.pdf");
/// A one-page PDF with no text layer and no image.
pub const BLANK_PDF: &[u8] = include_bytes!("../fixtures/blank.pdf");
/// A one-page PDF whose text is followed by a JPEG.
pub const RESOURCE_PDF: &[u8] = include_bytes!("../fixtures/resource.pdf");
/// `text.pdf`'s page followed by `scanned.pdf`'s OCR'd page.
pub const MIXED_PDF: &[u8] = include_bytes!("../fixtures/mixed.pdf");
/// The same scan-like line of text as `scanned.pdf`, as a standalone PNG.
pub const IMAGE_PNG: &[u8] = include_bytes!("../fixtures/image.png");
/// Three native-text pages of accented Latin, the same JPEG on pages 1 and 2,
/// and one sentence repeated at the end of every page.
pub const UNICODE_PDF: &[u8] = include_bytes!("../fixtures/unicode.pdf");
/// Three slides of CJK and accented Latin, the same PNG on slides 2 and 3, and
/// one sentence repeated on every slide.
pub const UNICODE_PPTX: &[u8] = include_bytes!("../fixtures/unicode.pptx");
/// A plain text note with no page structure.
pub const NOTE_TXT: &[u8] = include_bytes!("../fixtures/note.txt");
/// A spreadsheet whose cell text is retained without a sheet unit.
pub const OFFICE_XLSX: &[u8] = include_bytes!("../fixtures/office.xlsx");

/// The exact text of each page of [`UNICODE_PDF`].
pub const UNICODE_PDF_PAGES: [&str; 3] = [
    "Résumé de l'enquête: la façade est en travaux.\nRepeated line: the café figures agree.",
    "Deuxième page: les données provisoires.\nRepeated line: the café figures agree.",
    "Troisième page: le coût total est 1 250 euros.\nRepeated line: the café figures agree.",
];

/// The sentence repeated on every page of [`UNICODE_PDF`].
pub const UNICODE_PDF_REPEATED: &str = "Repeated line: the café figures agree.";

/// The exact concatenation of [`UNICODE_PDF`]'s pages, as the extractor joins
/// them.
pub fn unicode_pdf_text() -> String {
    UNICODE_PDF_PAGES.join("\n\n")
}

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

    /// Wait for a failed result and return it.
    pub async fn wait_for_failure(&self, namespace: NamespaceId, document_id: &str) -> ResultState {
        let deadline = tokio::time::Instant::now() + WAIT;
        loop {
            let result = self.head(namespace, document_id).await.result;
            if matches!(result, ResultState::Failed { .. }) {
                return result;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "document {document_id} never recorded a failure; last result {result:?}"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    /// A document's reader projection.
    pub async fn outline(&self, namespace: NamespaceId, document_id: &str) -> DocumentOutline {
        self.research()
            .outline(namespace, document_id)
            .await
            .unwrap()
    }

    /// One page of a collection's listing.
    pub async fn documents(
        &self,
        namespace: NamespaceId,
        include_trashed: bool,
        offset: usize,
        limit: usize,
    ) -> DocumentPage {
        self.research()
            .documents(namespace, include_trashed, offset, limit)
            .await
            .unwrap()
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
    /// Nothing is extracted: the original's membership is written by the
    /// import and the known evidence is committed by the caller's fixture, so
    /// a test can state the exact text, ranges, figures and revision it
    /// expects. `Storage::commit_extraction` is a public operation, not a
    /// test-only API.
    pub async fn known_document(
        &self,
        namespace: NamespaceId,
        name: &str,
        original: &[u8],
        extraction: Extraction,
    ) -> String {
        let path = self.path(name, original);
        let outcome = self
            .state
            .storage
            .read()
            .await
            .import_original(namespace, &path)
            .await
            .unwrap();
        assert!(!outcome.duplicate, "{name} was already a member");
        let document_id = outcome.document.id;
        let committed = self
            .state
            .storage
            .read()
            .await
            .commit_extraction(namespace, &document_id, extraction)
            .await
            .unwrap();
        assert_eq!(
            committed,
            insight_core::storage::CommitOutcome::Written,
            "{name}'s known evidence was not published"
        );
        document_id
    }

    /// Replace a document's evidence with known text.
    pub async fn commit_text(
        &self,
        namespace: NamespaceId,
        document_id: &str,
        text: &str,
    ) -> String {
        let extraction = text_extraction(text);
        let committed = self
            .state
            .storage
            .read()
            .await
            .commit_extraction(namespace, document_id, extraction)
            .await
            .unwrap();
        assert_eq!(
            committed,
            insight_core::storage::CommitOutcome::Written,
            "{document_id}'s evidence was not published"
        );
        self.head(namespace, document_id)
            .await
            .revision()
            .unwrap()
            .to_string()
    }

    /// Queue the index writes a startup would queue, without extracting.
    pub async fn reindex(&self, namespace: NamespaceId) {
        self.state
            .pipeline
            .resume_collection(namespace, &self.state.search)
            .await
            .unwrap();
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

    /// Store bytes and publish them as a `blob/` entry, as an import does.
    async fn reference_bytes(&self, namespace: NamespaceId, bytes: &[u8]) -> Hash {
        let tag = self
            .state
            .storage
            .read()
            .await
            .blobs
            .add_slice(bytes)
            .await
            .unwrap();
        self.state
            .storage
            .read()
            .await
            .blobs
            .tags()
            .set(tag.hash.to_string(), tag.hash_and_format())
            .await
            .unwrap();
        let document = self.open_replica(namespace).await;
        document
            .set_hash(
                self.state.storage.read().await.author_id(),
                blob_key(&tag.hash.to_hex()).into_bytes(),
                tag.hash,
                bytes.len() as u64,
            )
            .await
            .unwrap();
        document.close().await.unwrap();
        tag.hash
    }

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

    /// Write one entry under `author`, publishing `bytes` first and pointing
    /// the entry at them.
    async fn write_entry(&self, namespace: NamespaceId, author: AuthorId, key: &str, bytes: &[u8]) {
        let hash = self.reference_bytes(namespace, bytes).await;
        let document = self.open_replica(namespace).await;
        document
            .set_hash(author, key.as_bytes().to_vec(), hash, bytes.len() as u64)
            .await
            .unwrap();
        document.close().await.unwrap();
    }

    /// Record a document as a synced peer's import: the original and its
    /// membership are local, but a different author imported it, so this node
    /// does not extract it on its own.
    pub async fn peer_import(&self, namespace: NamespaceId, name: &str, bytes: &[u8]) -> String {
        let author = self
            .state
            .storage
            .read()
            .await
            .docs()
            .author_create()
            .await
            .unwrap();
        let hash = self.reference_bytes(namespace, bytes).await;
        let document_id = hash.to_hex();
        let record = DocumentRecord {
            name: name.to_string(),
            imported_by: author,
            imported_at: chrono::Utc::now().to_rfc3339(),
            membership: Membership::Active,
        };
        let record_bytes = serde_json::to_vec(&record).unwrap();
        self.write_entry(namespace, author, &doc_key(&document_id), &record_bytes)
            .await;
        document_id
    }

    /// A document whose membership entry arrived but whose record content has
    /// not.
    ///
    /// The `doc/` key is known, so the document is a member, but nothing can be
    /// said about its name or membership until the blob arrives.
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

    /// An active document whose result entry arrived but whose result content
    /// has not.
    pub async fn result_without_content(&self, namespace: NamespaceId, name: &str) -> String {
        let document_id = self
            .import_pending(namespace, name, b"bytes for a pending result")
            .await;
        let result = ResultRecord::Ready {
            evidence: Hash::new(b"evidence that has not arrived").to_hex(),
            mime: "application/pdf".to_string(),
            units: None,
        };
        let result_bytes = serde_json::to_vec(&result).unwrap();
        let missing_hash = Hash::new(&result_bytes);
        let document = self.open_replica(namespace).await;
        document
            .set_hash(
                self.state.storage.read().await.author_id(),
                result_key(&document_id).into_bytes(),
                missing_hash,
                result_bytes.len() as u64,
            )
            .await
            .unwrap();
        document.close().await.unwrap();
        document_id
    }

    /// An active document whose published result names evidence bytes that
    /// have not been downloaded.
    pub async fn ready_result_without_evidence(
        &self,
        namespace: NamespaceId,
        name: &str,
    ) -> String {
        let document_id = self
            .import_pending(namespace, name, b"bytes for pending evidence")
            .await;
        let result = ResultRecord::Ready {
            evidence: Hash::new(b"evidence bytes that are not local").to_hex(),
            mime: "application/pdf".to_string(),
            units: None,
        };
        let result_bytes = serde_json::to_vec(&result).unwrap();
        self.write_entry(
            namespace,
            self.state.storage.read().await.author_id(),
            &result_key(&document_id),
            &result_bytes,
        )
        .await;
        document_id
    }

    /// Write an active membership without extracting anything.
    async fn import_pending(&self, namespace: NamespaceId, name: &str, bytes: &[u8]) -> String {
        let path = self.path(name, bytes);
        let outcome = self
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
            "membership alone is not a result"
        );
        outcome.document.id
    }
}

/// Evidence for known text with no units, figures or diagnostics.
pub fn text_extraction(text: &str) -> Extraction {
    Extraction {
        mime: "text/plain".to_string(),
        text: text.to_string(),
        units: None,
        locations: Vec::new(),
        figures: Vec::new(),
        diagnostics: Default::default(),
    }
}
