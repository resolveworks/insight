//! Scoped research tools for the Insight agent.
//!
//! Each tool implements rig's [`Tool`] trait with typed
//! arguments and model-facing JSON schemas. Every tool is fixed to the
//! conversation's collection and calls the same operations the desktop reader
//! uses ([`crate::research`]): documents are addressed by their id and evidence
//! by its revision, never by a blob hash, path or URL.
//!
//! Search, find and text reads return bounded passages with conversation-scoped
//! handles. The transcript uses these stored tool outputs to resolve quotes.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use rig::message::{ImageMediaType, ToolResultContent};
use rig::tool::{Tool, ToolContext, ToolExecutionError, ToolOutput};
use rig_core::tool::args_schema;
use serde::{Deserialize, Serialize};

use crate::pipeline::SearchCoverage;
use crate::research::{DocumentPage, Passage, Research, ResearchError, FIND_LIMIT};

use crate::AppState;

/// Maximum number of documents [`SearchCollection`] returns.
const SEARCH_LIMIT: usize = 25;
/// Maximum number of documents [`ListDocuments`] shows.
const MAX_DOCUMENTS_TO_SHOW: usize = 25;
/// Bytes read by [`ReadDocument`] when `max_bytes` is omitted.
const DEFAULT_READ_BYTES: usize = 4_000;

/// Per-run state shared by the research tools.
#[derive(Clone)]
pub struct ToolState {
    research: Research,
    /// The conversation's collection: the only collection the tools cover.
    collection_id: String,
    /// Whether the run's model can view images.
    native_images: bool,
    history_len: usize,
    next_passage: Arc<AtomicUsize>,
}

impl ToolState {
    /// Build collection-scoped tool state for one model run, starting after
    /// `history_len` stored messages.
    pub fn new(
        state: &AppState,
        collection_id: String,
        native_images: bool,
        history_len: usize,
    ) -> Self {
        Self {
            research: Research::for_app(state),
            collection_id,
            native_images,
            history_len,
            next_passage: Arc::new(AtomicUsize::new(1)),
        }
    }

    fn passage_handle(&self) -> String {
        // Runs in one conversation are serialized. Their starting message
        // counts differ; the shared counter distinguishes passages in a run.
        let passage = self.next_passage.fetch_add(1, Ordering::Relaxed);
        format!("p{}-{passage}", self.history_len)
    }

    /// The scoped operations these tools call.
    pub fn research(&self) -> &Research {
        &self.research
    }

    /// The run's collection id.
    pub fn collection_id(&self) -> &str {
        &self.collection_id
    }
}

/// Parse the run's collection id, reporting an invalid scope as tool args.
fn namespace(state: &ToolState) -> Result<iroh_docs::NamespaceId, ToolExecutionError> {
    state
        .collection_id
        .parse::<iroh_docs::NamespaceId>()
        .map_err(|_| {
            ToolExecutionError::invalid_args(format!(
                "collection {} is not a valid namespace ID",
                state.collection_id
            ))
        })
}

/// Present a scoped-read failure to the model.
fn research_error(error: ResearchError) -> ToolExecutionError {
    match error {
        ResearchError::NotFound { .. } => ToolExecutionError::not_found(error.to_string()),
        ResearchError::InvalidFindText | ResearchError::InvalidRange { .. } => {
            ToolExecutionError::invalid_args(error.to_string())
        }
        ResearchError::SearchChecking
        | ResearchError::NotExtracted { .. }
        | ResearchError::WaitingForContent { .. }
        | ResearchError::StaleRevision { .. }
        | ResearchError::ArtifactNotFound { .. } => ToolExecutionError::other(error.to_string()),
        ResearchError::Storage(error) => {
            ToolExecutionError::from_error(std::io::Error::other(error.to_string()))
        }
    }
}

// ==================== search_collection ====================

/// Keyword search over the conversation's collection.
pub struct SearchCollection {
    state: ToolState,
}

impl SearchCollection {
    /// Build the tool over one run's state.
    pub fn new(state: ToolState) -> Self {
        Self { state }
    }
}

/// Arguments of [`SearchCollection`].
#[derive(Deserialize, schemars::JsonSchema)]
pub struct SearchArgs {
    /// The keyword search query.
    pub query: String,
    /// Number of ranked documents to skip (default 0). For another page,
    /// use `next_offset` from a search with the same query.
    pub offset: Option<usize>,
}

/// The search tool's ranked results with citable passage handles.
#[derive(Debug, Serialize, Deserialize)]
pub struct SearchOutput {
    /// Count in the index snapshot, before the tool's limit and storage checks.
    pub total_hits: usize,
    /// Offset for the next page of documents, or null at the end.
    pub next_offset: Option<usize>,
    /// The returned documents in rank order.
    pub hits: Vec<SearchToolHit>,
    /// Search completeness, even when no matches are returned.
    pub coverage: SearchCoverage,
}

/// One ranked document with a citable preview.
#[derive(Debug, Serialize, Deserialize)]
pub struct SearchToolHit {
    /// The document's relevance score.
    pub score: f64,
    /// Whether only part of the text is indexed for discovery.
    pub partially_indexed: bool,
    /// Individual body hits, not a count of literal occurrences of the query.
    pub match_count: usize,
    /// A single citable preview of this document.
    pub passage: ToolPassage,
}

impl Tool for SearchCollection {
    const NAME: &'static str = "search_collection";
    type Args = SearchArgs;
    type Output = SearchOutput;
    type Error = ToolExecutionError;

    fn description(&self) -> String {
        format!(
            "Discover documents by keyword in their text and filenames. Returns up to {SEARCH_LIMIT} ranked documents with one citable preview each (the opening for filename-only hits). `match_count` counts individual keyword matches, not exact phrases. For more documents, pass a non-null `next_offset` as `offset`. Check `coverage` even on empty pages. Use the preview citation's `document_id` and `revision` with `find_in_document` for literal matches or `read_document` for more context."
        )
    }

    fn parameters(&self) -> serde_json::Value {
        args_schema::<SearchArgs>()
    }

    async fn call(
        &self,
        _context: &mut ToolContext,
        args: SearchArgs,
    ) -> Result<SearchOutput, ToolExecutionError> {
        let namespace = namespace(&self.state)?;

        let response = self
            .state
            .research()
            .search(
                namespace,
                &args.query,
                args.offset.unwrap_or(0),
                SEARCH_LIMIT,
            )
            .await
            .map_err(research_error)?;

        log::info!("Search completed: hits={}", response.hits.len());
        Ok(SearchOutput {
            total_hits: response.total_hits,
            next_offset: response.next_offset,
            coverage: response.coverage,
            hits: response
                .hits
                .into_iter()
                .map(|hit| SearchToolHit {
                    score: hit.score,
                    partially_indexed: hit.partially_indexed,
                    match_count: hit.match_count,
                    passage: ToolPassage {
                        handle: self.state.passage_handle(),
                        passage: hit.passage,
                    },
                })
                .collect(),
        })
    }
}

// ==================== find_in_document ====================

/// Literal search in one known document, including text outside the index.
pub struct FindInDocument {
    state: ToolState,
}

impl FindInDocument {
    /// Build the tool over one run's state.
    pub fn new(state: ToolState) -> Self {
        Self { state }
    }
}

/// Arguments of [`FindInDocument`].
#[derive(Deserialize, schemars::JsonSchema)]
pub struct FindArgs {
    /// Document ID from a search, listing or citation.
    pub document: String,
    /// Literal text to locate, case-insensitive (1–256 UTF-8 bytes).
    pub query: String,
    /// Use the citation's revision when available, including for the next page.
    pub revision: Option<String>,
    /// Occurrences to skip (default 0); use the previous page's `next_offset`.
    pub offset: Option<usize>,
}

/// One page of citable matches within a document.
#[derive(Debug, Serialize, Deserialize)]
pub struct FindOutput {
    /// Matches in document order.
    pub passages: Vec<ToolPassage>,
    /// Occurrences to skip, or null at the end.
    pub next_offset: Option<usize>,
}

impl Tool for FindInDocument {
    const NAME: &'static str = "find_in_document";
    type Args = FindArgs;
    type Output = FindOutput;
    type Error = ToolExecutionError;

    fn description(&self) -> String {
        format!("Find literal text (ignoring case) in one document's full extraction, even beyond the index. Returns up to {FIND_LIMIT} non-overlapping occurrences in document order with citable context. For more matches, pass a non-null `next_offset` as `offset`. To read further, use `read_document` with the citation's start_byte, not this tool's offset.")
    }

    fn parameters(&self) -> serde_json::Value {
        args_schema::<FindArgs>()
    }

    async fn call(
        &self,
        _context: &mut ToolContext,
        args: FindArgs,
    ) -> Result<FindOutput, ToolExecutionError> {
        let page = self
            .state
            .research()
            .find(
                namespace(&self.state)?,
                &args.document,
                args.revision.as_deref(),
                &args.query,
                args.offset.unwrap_or(0),
            )
            .await
            .map_err(research_error)?;
        Ok(FindOutput {
            passages: page
                .passages
                .into_iter()
                .map(|passage| ToolPassage {
                    handle: self.state.passage_handle(),
                    passage,
                })
                .collect(),
            next_offset: page.next_offset,
        })
    }
}

// ==================== read_document ====================

/// Read a bounded passage, or a figure, of one document.
pub struct ReadDocument {
    state: ToolState,
}

impl ReadDocument {
    /// Build the tool over one run's state.
    pub fn new(state: ToolState) -> Self {
        Self { state }
    }
}

/// Arguments of [`ReadDocument`].
#[derive(Deserialize, schemars::JsonSchema)]
pub struct ReadArgs {
    /// The document id from a search hit, listing or citation.
    pub document: String,
    /// The evidence revision from a citation. Omit to read the current
    /// revision.
    pub revision: Option<String>,
    /// UTF-8 byte offset to start reading at (default 0). Use a passage's
    /// `citation.start_byte`.
    pub offset: Option<usize>,
    /// Maximum bytes to return (default 4000, maximum 32768).
    pub max_bytes: Option<usize>,
    /// To open a figure instead of text, pass its zero-based `occurrence`
    /// from the passage's `figures` list.
    pub figure: Option<usize>,
}

/// A citable passage returned by search, find or a text read.
#[derive(Debug, Serialize, Deserialize)]
pub struct ToolPassage {
    /// Handle for this passage, scoped to the conversation.
    pub handle: String,
    /// The passage and its evidence.
    #[serde(flatten)]
    pub passage: Passage,
}

/// The exact retained figure addressed by a successful tool read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FigureReference {
    /// Collection in which the source was read.
    pub collection_id: String,
    /// Hash of the original source bytes.
    pub document_id: String,
    /// The immutable extraction root.
    pub revision: String,
    /// The zero-based figure occurrence.
    pub occurrence: usize,
}

/// The source and description of a figure read, even when no image is sent.
#[derive(Debug, Serialize, Deserialize)]
pub struct ReadFigure {
    /// Exact occurrence returned by the tool.
    pub figure: FigureReference,
    /// What the model can know about the image returned alongside this result.
    pub description: String,
}

/// The structured source data in a successful `read_document` result.
#[derive(Deserialize)]
#[serde(untagged)]
pub(crate) enum ReadEvidence {
    Passage(ToolPassage),
    Figure(ReadFigure),
}

impl Tool for ReadDocument {
    const NAME: &'static str = "read_document";
    type Args = ReadArgs;
    type Output = ToolOutput;
    type Error = ToolExecutionError;

    fn description(&self) -> String {
        "Read a bounded passage of a document's extracted text, or open one of its figures. Use the returned handle to cite exact wording from the passage in your answer. Pass the revision when you have it: offsets and figures belong to one extraction. To open a Markdown image, match its destination to `href` in the passage's `figures` list and pass that `occurrence` as `figure`.".to_string()
    }

    fn parameters(&self) -> serde_json::Value {
        args_schema::<ReadArgs>()
    }

    async fn call(
        &self,
        _context: &mut ToolContext,
        args: ReadArgs,
    ) -> Result<ToolOutput, ToolExecutionError> {
        let namespace = namespace(&self.state)?;

        if let Some(occurrence) = args.figure {
            return self
                .open_figure(
                    namespace,
                    &args.document,
                    args.revision.as_deref(),
                    occurrence,
                )
                .await;
        }

        let passage = self
            .state
            .research()
            .read(
                namespace,
                &args.document,
                args.revision.as_deref(),
                args.offset.unwrap_or(0),
                args.max_bytes.unwrap_or(DEFAULT_READ_BYTES),
            )
            .await
            .map_err(research_error)?;

        let output = ToolPassage {
            handle: self.state.passage_handle(),
            passage,
        };
        let value = serde_json::to_value(output).map_err(ToolExecutionError::from_error)?;
        Ok(ToolOutput::json(value))
    }
}

impl ReadDocument {
    /// Open one figure, as an image for a vision-capable model and as an
    /// honest description otherwise.
    async fn open_figure(
        &self,
        namespace: iroh_docs::NamespaceId,
        document: &str,
        revision: Option<&str>,
        occurrence: usize,
    ) -> Result<ToolOutput, ToolExecutionError> {
        let (revision, figure) = self
            .state
            .research()
            .figure(namespace, document, revision, occurrence)
            .await
            .map_err(research_error)?;

        let media_type = self
            .state
            .native_images
            .then(|| ImageMediaType::sniff(&figure.bytes))
            .flatten();
        let note = if media_type.is_some() {
            "The image accompanies this result."
        } else {
            "No image can be shown in this response; read the surrounding text instead."
        };
        let reference = ReadFigure {
            figure: FigureReference {
                collection_id: namespace.to_string(),
                document_id: document.to_string(),
                revision,
                occurrence,
            },
            description: format!("Figure {occurrence} ({}). {note}", figure.mime),
        };
        let value = serde_json::to_value(reference).map_err(ToolExecutionError::from_error)?;
        match media_type {
            Some(media_type) => ToolOutput::content(vec![
                ToolResultContent::Json { value },
                ToolResultContent::image_raw(figure.bytes, Some(media_type), None),
            ]),
            None => Ok(ToolOutput::json(value)),
        }
    }
}

// ==================== list_documents ====================

/// List the conversation's collection documents.
pub struct ListDocuments {
    state: ToolState,
}

impl ListDocuments {
    /// Build the tool over one run's state.
    pub fn new(state: ToolState) -> Self {
        Self { state }
    }
}

/// Arguments of [`ListDocuments`].
#[derive(Deserialize, schemars::JsonSchema)]
pub struct ListDocumentsArgs {}

impl Tool for ListDocuments {
    const NAME: &'static str = "list_documents";
    type Args = ListDocumentsArgs;
    type Output = DocumentPage;
    type Error = ToolExecutionError;

    fn description(&self) -> String {
        format!(
            "List up to {MAX_DOCUMENTS_TO_SHOW} visible documents by name with their extraction status. `total` counts visible documents in the local catalog, which can lag during indexing or sync; check `coverage`. Use `search_collection` to find indexed evidence beyond this preview."
        )
    }

    fn parameters(&self) -> serde_json::Value {
        args_schema::<ListDocumentsArgs>()
    }

    async fn call(
        &self,
        _context: &mut ToolContext,
        _args: ListDocumentsArgs,
    ) -> Result<DocumentPage, ToolExecutionError> {
        let namespace = namespace(&self.state)?;
        let page = self
            .state
            .research()
            .documents(namespace, MAX_DOCUMENTS_TO_SHOW)
            .await
            .map_err(research_error)?;
        Ok(page)
    }
}

#[cfg(test)]
mod tests {
    use rig::message::DocumentSourceKind;
    use rig::tool::{Tool, ToolContext, ToolErrorKind};

    use super::*;
    use crate::pipeline::SearchState;
    use crate::research::{Citation, DocumentStatus};

    const TEXT_PDF: &[u8] = include_bytes!("../../tests/fixtures/text.pdf");
    const RESOURCE_PDF: &[u8] = include_bytes!("../../tests/fixtures/resource.pdf");

    async fn app() -> (tempfile::TempDir, crate::AppState) {
        let temp_dir = tempfile::tempdir().unwrap();
        let config = crate::Config {
            data_dir: temp_dir.path().to_path_buf(),
            iroh_dir: temp_dir.path().join("iroh"),
            search_dir: temp_dir.path().join("search"),
            settings_file: temp_dir.path().join("settings.json"),
            conversations_dir: temp_dir.path().join("conversations"),
        };
        std::fs::create_dir_all(&config.iroh_dir).unwrap();
        std::fs::create_dir_all(&config.search_dir).unwrap();
        let (state, _events) = crate::AppState::new(config).await.unwrap();
        (temp_dir, state)
    }

    /// Create a collection, import one fixture into it, and wait until the
    /// document is searchable.
    async fn import_and_wait(
        app: &crate::AppState,
        path: &std::path::Path,
        query: &str,
    ) -> (iroh_docs::NamespaceId, String) {
        let (namespace, _) = app.storage.create_collection("Research").await.unwrap();
        app.pipeline
            .import_files(namespace, vec![path.to_path_buf()])
            .await
            .unwrap();

        let research = app.research();
        let document_id = tokio::time::timeout(std::time::Duration::from_secs(120), async {
            loop {
                let result = research.search(namespace, query, 0, 10).await.unwrap();
                if let Some(hit) = result.hits.into_iter().next() {
                    break hit.document_id;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the imported document never became searchable");

        (namespace, document_id)
    }

    fn scope(app: &crate::AppState, namespace: iroh_docs::NamespaceId, images: bool) -> ToolState {
        ToolState::new(app, namespace.to_string(), images, 0)
    }

    async fn search(state: &ToolState, query: &str) -> Result<SearchOutput, ToolExecutionError> {
        SearchCollection::new(state.clone())
            .call(
                &mut ToolContext::new(),
                SearchArgs {
                    query: query.to_string(),
                    offset: None,
                },
            )
            .await
    }

    async fn read(state: &ToolState, args: ReadArgs) -> Result<ToolOutput, ToolExecutionError> {
        ReadDocument::new(state.clone())
            .call(&mut ToolContext::new(), args)
            .await
    }

    fn image_bytes(output: &ToolOutput) -> Option<&[u8]> {
        output.as_content().iter().find_map(|part| match part {
            ToolResultContent::Image(image) => match &image.data {
                DocumentSourceKind::Raw(bytes) => Some(bytes.as_slice()),
                _ => None,
            },
            _ => None,
        })
    }

    /// A search hit's citation resolves to the same text through `read_document`.
    #[tokio::test(flavor = "multi_thread")]
    async fn search_hit_citation_reads_the_same_text() {
        let (temp, app) = app().await;
        let path = temp.path().join("text.pdf");
        std::fs::write(&path, TEXT_PDF).unwrap();
        let (namespace, document_id) = import_and_wait(&app, &path, "digital").await;
        let state = scope(&app, namespace, false);

        let response = search(&state, "digital").await.unwrap();
        let ToolPassage { handle, passage } = &response.hits[0].passage;
        let (quote, text) = passage.quote().expect("a body match has a quote");
        assert_eq!(quote.document_id, document_id);
        assert_eq!(text, "digital");
        assert_eq!(
            quote.start_byte,
            passage.citation.start_byte + passage.text().find("digital").unwrap()
        );

        let output = read(
            &state,
            ReadArgs {
                document: quote.document_id,
                revision: Some(quote.revision),
                offset: Some(quote.start_byte),
                max_bytes: Some(32),
                figure: None,
            },
        )
        .await
        .unwrap();
        let read: ToolPassage = serde_json::from_value(output.as_json().unwrap().clone()).unwrap();
        assert!(read.passage.text().starts_with("digital"));
        assert_ne!(
            &read.handle, handle,
            "each returned passage has its own handle"
        );
    }

    /// A filename-only hit carries no fabricated body quote.
    #[tokio::test(flavor = "multi_thread")]
    async fn filename_only_hit_has_no_quote() {
        let (temp, app) = app().await;
        let path = temp.path().join("quarterly_report.pdf");
        std::fs::write(&path, TEXT_PDF).unwrap();
        let (namespace, _) = import_and_wait(&app, &path, "digital").await;
        let state = scope(&app, namespace, false);

        let response = search(&state, "quarterly_report").await.unwrap();
        assert_eq!(response.hits.len(), 1);
        assert_eq!(response.hits[0].match_count, 0);
        assert!(response.hits[0].passage.passage.quote().is_none());
    }

    /// A figure can be opened by occurrence: as an image for a vision-capable
    /// model, and as an honest description for a text-only one.
    #[tokio::test(flavor = "multi_thread")]
    async fn figure_is_opened_by_occurrence() {
        let (temp, app) = app().await;
        let path = temp.path().join("resource.pdf");
        std::fs::write(&path, RESOURCE_PDF).unwrap();
        let (namespace, document_id) = import_and_wait(&app, &path, "Figure evidence").await;

        // The figure is discoverable from a plain text passage: the passage
        // carries the document's occurrence list, not a unit association.
        let text_state = scope(&app, namespace, false);
        let output = read(
            &text_state,
            ReadArgs {
                document: document_id.clone(),
                revision: None,
                offset: None,
                max_bytes: None,
                figure: None,
            },
        )
        .await
        .unwrap();
        let ToolPassage { passage, .. } =
            serde_json::from_value(output.as_json().unwrap().clone()).unwrap();
        assert_eq!(passage.figures.len(), 1);
        assert_eq!(passage.figures[0].occurrence, 0);
        assert_eq!(passage.figures[0].mime, "image/jpeg");
        assert!(passage
            .text()
            .contains(&format!("]({})", passage.figures[0].href)));

        // An omitted revision still yields a reference to the exact extraction.
        let output = read(
            &text_state,
            ReadArgs {
                document: document_id.clone(),
                revision: None,
                offset: None,
                max_bytes: None,
                figure: Some(0),
            },
        )
        .await
        .unwrap();
        assert!(image_bytes(&output).is_none());
        let reference: ReadFigure =
            serde_json::from_value(output.as_json().unwrap().clone()).unwrap();
        assert_eq!(
            reference.figure,
            FigureReference {
                collection_id: namespace.to_string(),
                document_id: document_id.clone(),
                revision: passage.citation.revision,
                occurrence: 0,
            }
        );
        assert!(reference.description.contains("No image can be shown"));

        let image_state = scope(&app, namespace, true);
        let output = read(
            &image_state,
            ReadArgs {
                document: document_id,
                revision: Some(reference.figure.revision),
                offset: None,
                max_bytes: None,
                figure: Some(0),
            },
        )
        .await
        .unwrap();
        let bytes = image_bytes(&output).expect("a vision model receives the image");
        assert!(bytes.starts_with(&[0xff, 0xd8, 0xff]), "the source's JPEG");
    }

    /// A citation's offsets are never applied to a different extraction.
    #[tokio::test(flavor = "multi_thread")]
    async fn stale_citation_is_refused() {
        let (temp, app) = app().await;
        let path = temp.path().join("text.pdf");
        std::fs::write(&path, TEXT_PDF).unwrap();
        let (namespace, document_id) = import_and_wait(&app, &path, "digital").await;
        let state = scope(&app, namespace, false);

        let response = search(&state, "digital").await.unwrap();
        let (quote, _) = response.hits[0]
            .passage
            .passage
            .quote()
            .expect("a body match has a quote");
        // Publish different evidence and select it, as a peer's re-extraction
        // would.
        let new_root = app
            .storage
            .publish_extraction(
                namespace,
                &document_id,
                crate::Extraction {
                    parser: Default::default(),
                    mime: "application/pdf".into(),
                    text: "completely different evidence".into(),
                    resources: Vec::new(),
                    diagnostics: Default::default(),
                },
            )
            .await
            .unwrap();
        app.storage
            .select_extraction(namespace, &document_id, &new_root)
            .await
            .unwrap();

        let error = read(
            &state,
            ReadArgs {
                document: document_id.clone(),
                revision: Some(quote.revision.clone()),
                offset: Some(quote.start_byte),
                max_bytes: Some(16),
                figure: None,
            },
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("no longer its evidence"));

        let err = read(
            &state,
            ReadArgs {
                document: document_id,
                revision: Some("not-a-retained-root".into()),
                offset: Some(0),
                max_bytes: Some(16),
                figure: None,
            },
        )
        .await
        .unwrap_err();
        assert_eq!(err.kind(), ToolErrorKind::Other);
        assert!(err.to_string().contains("no longer its evidence"), "{err}");
    }

    /// A trashed document is not searchable and cannot be read.
    #[tokio::test(flavor = "multi_thread")]
    async fn trashed_document_is_hidden_and_unreadable() {
        let (temp, app) = app().await;
        let path = temp.path().join("text.pdf");
        std::fs::write(&path, TEXT_PDF).unwrap();
        let (namespace, document_id) = import_and_wait(&app, &path, "digital").await;
        let state = scope(&app, namespace, false);

        app.storage
            .trash_document(namespace, &document_id)
            .await
            .unwrap();

        let response = search(&state, "digital").await.unwrap();
        assert!(response.hits.is_empty());
        assert_eq!(response.coverage.evidence, SearchState::Incomplete);
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while search(&state, "digital").await.unwrap().total_hits != 0 {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("search did not trigger reconciliation of the trashed hit");
        let err = read(
            &state,
            ReadArgs {
                document: document_id,
                revision: None,
                offset: None,
                max_bytes: None,
                figure: None,
            },
        )
        .await
        .unwrap_err();
        assert_eq!(err.kind(), ToolErrorKind::NotFound);
    }

    /// The collection scope is the conversation's: another collection's
    /// document does not exist for these tools.
    #[tokio::test(flavor = "multi_thread")]
    async fn documents_outside_the_scope_are_not_found() {
        let (temp, app) = app().await;
        let path = temp.path().join("text.pdf");
        std::fs::write(&path, TEXT_PDF).unwrap();
        let (_, document_id) = import_and_wait(&app, &path, "digital").await;
        let other = app.storage.create_collection("Other").await.unwrap().0;
        let state = scope(&app, other, false);

        assert!(search(&state, "digital").await.unwrap().hits.is_empty());
        let err = read(
            &state,
            ReadArgs {
                document: document_id,
                revision: None,
                offset: None,
                max_bytes: None,
                figure: None,
            },
        )
        .await
        .unwrap_err();
        assert_eq!(err.kind(), ToolErrorKind::NotFound);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn list_documents_reports_status_and_totals() {
        let (temp, app) = app().await;
        let path = temp.path().join("text.pdf");
        std::fs::write(&path, TEXT_PDF).unwrap();
        let (namespace, document_id) = import_and_wait(&app, &path, "digital").await;

        let page = ListDocuments::new(scope(&app, namespace, false))
            .call(&mut ToolContext::new(), ListDocumentsArgs {})
            .await
            .unwrap();
        assert_eq!(page.total, 1);
        let [document] = page.documents.as_slice() else {
            panic!("expected one listed document: {page:?}");
        };
        assert_eq!(document.id, document_id);
        assert_eq!(document.name.as_deref(), Some("text.pdf"));
        assert!(matches!(document.status, DocumentStatus::Ready { .. }));
        assert_eq!(document.partially_indexed, Some(false));

        // Bypass the pipeline to leave a stale row behind in the catalog.
        app.storage
            .trash_document(namespace, &document_id)
            .await
            .unwrap();
        let list = ListDocuments::new(scope(&app, namespace, false));
        let mut context = ToolContext::new();
        let stale = list.call(&mut context, ListDocumentsArgs {}).await.unwrap();
        assert!(stale.documents.is_empty());
        assert_eq!(stale.coverage.catalog, SearchState::Incomplete);
        assert_eq!(stale.coverage.evidence, SearchState::Incomplete);
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while list
                .call(&mut context, ListDocumentsArgs {})
                .await
                .unwrap()
                .total
                != 0
            {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the listing did not trigger reconciliation of the trashed row");
    }

    /// Tool schemas name their required arguments.
    #[tokio::test]
    async fn tool_definitions_declare_required_params() {
        let (temp, app) = app().await;
        let state = ToolState::new(&app, temp.path().display().to_string(), false, 0);
        assert_eq!(
            SearchCollection::new(state.clone()).parameters()["required"],
            serde_json::json!(["query"])
        );
        assert_eq!(
            ReadDocument::new(state.clone()).parameters()["required"],
            serde_json::json!(["document"])
        );
        assert_eq!(ListDocuments::NAME, "list_documents");
    }

    /// The citation a hit carries is the exact document and revision that the
    /// passage was sliced from.
    #[tokio::test(flavor = "multi_thread")]
    async fn citations_name_the_document_and_revision() {
        let (temp, app) = app().await;
        let path = temp.path().join("text.pdf");
        std::fs::write(&path, TEXT_PDF).unwrap();
        let (namespace, document_id) = import_and_wait(&app, &path, "digital").await;
        let state = scope(&app, namespace, false);

        let response = search(&state, "digital").await.unwrap();
        let Citation {
            collection_id,
            document_id: cited,
            revision,
            ..
        } = response.hits[0].passage.passage.citation.clone();
        assert_eq!(collection_id, namespace.to_string());
        assert_eq!(cited, document_id);
        assert_eq!(
            revision,
            state
                .research()
                .read(namespace, &document_id, None, 0, 1)
                .await
                .unwrap()
                .citation
                .revision
        );
    }
}
