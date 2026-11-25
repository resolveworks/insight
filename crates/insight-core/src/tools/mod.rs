//! Document tools for the Insight agent.
//!
//! Each tool implements rig's [`Tool`](rig::tool::Tool) trait with typed
//! arguments and model-facing JSON schemas.
//!
//! Each tool owns a clone of its per-run [`ToolState`]. Rig's tool context is
//! reserved for serializable values, while the search index and iroh storage
//! are live handles shared with the rest of the app.
//!
//! Outputs are typed serializable structs; errors are
//! [`ToolExecutionError`] with precise kinds (e.g. `not_found`) so the runtime
//! can classify outcomes and the model receives safe, actionable feedback.

use std::sync::Arc;

use base64::Engine as _;
use iroh_blobs::Hash;
use rig::message::{ImageMediaType, ToolResultContent};
use rig::tool::{Tool, ToolContext, ToolExecutionError, ToolOutput};
use rig_core::tool::args_schema;
use serde::{Deserialize, Serialize};
use tokio::sync::RwLock;

use crate::search;
use crate::storage::{LatestExtraction, Storage};
use crate::text::{char_to_byte, SourceRange};

/// Per-run state shared by the document tools.
#[derive(Clone)]
pub struct ToolState {
    /// milli search index (shared for reads; LMDB handles concurrency)
    pub search: Arc<milli::Index>,
    /// iroh storage, read-locked during tool calls
    pub storage: Arc<RwLock<Storage>>,
    /// The conversation's collection: the only collection the tools cover.
    pub collection_id: String,
    tool_result_images: bool,
}

impl ToolState {
    /// Build collection-scoped tool state for one model run.
    pub fn new(state: &crate::AppState, collection_id: String, tool_result_images: bool) -> Self {
        Self {
            search: state.search.clone(),
            storage: state.storage.clone(),
            collection_id,
            tool_result_images,
        }
    }
}

/// Maximum number of documents returned by [`Search`].
const SEARCH_LIMIT: usize = 15;
/// Maximum characters read by [`ReadDocument`] when `max_chars` is omitted.
const DEFAULT_READ_CHARS: usize = 4_000;
/// Hard cap on characters returned by [`ReadDocument`].
const MAX_READ_CHARS: usize = 8_000;
/// Maximum document entries shown by [`ListDocuments`].
const MAX_DOCS_TO_SHOW: usize = 25;

/// Wrap an internal failure for safe model-facing presentation.
fn infrastructure_error(error: impl std::fmt::Display) -> ToolExecutionError {
    ToolExecutionError::from_error(std::io::Error::other(error.to_string()))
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

// ==================== search ====================

/// A bounded excerpt around the matching content of one document.
#[derive(Debug, Serialize)]
pub struct SearchExcerptResult {
    /// Excerpt text.
    pub content: String,
    /// Zero-based character offset of the excerpt in the extraction.
    pub offset: usize,
    /// Character offset one past the excerpt.
    pub next_offset: usize,
    /// Total character length of the extraction.
    pub total_length: usize,
    /// Source pages covered by the excerpt, when the extraction maps pages.
    pub source_range: Option<SourceRange>,
}

/// The exact text a search query matched in a document's content.
#[derive(Debug, Serialize)]
pub struct SearchQuoteResult {
    /// The exact matched substring.
    pub content: String,
    /// Zero-based Unicode character offset of the quote in the extraction.
    pub offset: usize,
    /// Unicode character offset one past the quote.
    pub next_offset: usize,
    /// Source pages covered by the quote, when the extraction maps pages.
    pub source_range: Option<SourceRange>,
}

/// One ranked document search hit.
#[derive(Debug, Serialize)]
pub struct SearchHitResult {
    /// Name of the matched document.
    pub document_name: String,
    /// Document ID (use with `read_document`).
    pub document_id: String,
    /// Extraction hash to pass to `read_document` when using a hit's offset.
    pub extraction_hash: String,
    /// Whether part of the document is outside the search index's coverage.
    pub partially_indexed: bool,
    /// Excerpt around the content match; `None` for a filename-only match.
    pub excerpt: Option<SearchExcerptResult>,
    /// Exact first content match; `None` for a filename-only match. The
    /// content can be reused verbatim as the document search query.
    pub quote: Option<SearchQuoteResult>,
    /// Relevance score.
    pub score: f64,
}

/// Output of [`Search`].
#[derive(Debug, Serialize)]
pub struct SearchOutput {
    /// Total number of matching documents before the limit.
    pub total_hits: usize,
    /// The returned hits.
    pub hits: Vec<SearchHitResult>,
}

/// Keyword search tool over the per-run collection scope.
pub struct Search {
    state: ToolState,
}

impl Search {
    pub fn new(state: ToolState) -> Self {
        Self { state }
    }
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct SearchArgs {
    /// The keyword search query.
    pub query: String,
}

impl Tool for Search {
    const NAME: &'static str = "search";
    type Args = SearchArgs;
    type Output = SearchOutput;
    type Error = ToolExecutionError;

    fn description(&self) -> String {
        "Keyword full-text search over whole documents in the collection. Returns up to 15 ranked documents with document IDs and an optional excerpt around the matching text. Use read_document with the document_id, extraction_hash, and excerpt offset to read further.".to_string()
    }

    fn parameters(&self) -> serde_json::Value {
        args_schema::<SearchArgs>()
    }

    async fn call(
        &self,
        _context: &mut ToolContext,
        args: SearchArgs,
    ) -> Result<SearchOutput, ToolExecutionError> {
        let state = &self.state;
        let query = args.query;
        tracing::info!(query = %query, "Executing keyword search");

        let namespace_id = namespace(state)?;
        let index = &*state.search;
        let params = search::SearchParams {
            query: &query,
            limit: SEARCH_LIMIT,
            offset: 0,
            collection_id: &state.collection_id,
        };

        let results = search::search_index(index, params).map_err(infrastructure_error)?;
        let storage = state.storage.read().await;
        let mut hits = Vec::with_capacity(results.hits.len());

        for hit in results.hits {
            let Some(latest) = storage
                .document_extraction(namespace_id, &hit.document_id)
                .await
                .map_err(infrastructure_error)?
            else {
                continue;
            };
            if latest.hash.to_hex() != hit.extraction_hash {
                continue;
            }

            let extraction = latest.extraction;
            let projection = extraction.project_text();
            let locate = |start_char, end_char| {
                let range = char_to_byte(projection.text(), start_char)
                    .zip(char_to_byte(projection.text(), end_char))
                    .and_then(|(start, end)| projection.markdown_range(start, end))
                    .ok_or_else(|| infrastructure_error("search match has no Markdown range"))?;
                Ok::<_, ToolExecutionError>((
                    extraction.markdown[..range.start].chars().count(),
                    extraction.markdown[..range.end].chars().count(),
                    extraction.source_range(range.start, range.end),
                ))
            };
            let (quote, excerpt) = match hit.excerpt {
                Some(excerpt) => {
                    let (offset, next_offset, source_range) =
                        locate(excerpt.matched.offset, excerpt.matched.next_offset)?;
                    let quote = SearchQuoteResult {
                        content: excerpt.matched.content,
                        offset,
                        next_offset,
                        source_range,
                    };
                    let (offset, next_offset, source_range) =
                        locate(excerpt.offset, excerpt.next_offset)?;
                    let excerpt = SearchExcerptResult {
                        content: excerpt.content,
                        offset,
                        next_offset,
                        total_length: extraction.markdown.chars().count(),
                        source_range,
                    };
                    (Some(quote), Some(excerpt))
                }
                None => (None, None),
            };

            hits.push(SearchHitResult {
                document_name: hit.document_name,
                document_id: hit.document_id,
                extraction_hash: hit.extraction_hash,
                partially_indexed: hit.partially_indexed,
                excerpt,
                quote,
                score: search::compute_hit_score(&hit.scores),
            });
        }

        tracing::info!(query = %query, hits = hits.len(), "Search completed");

        Ok(SearchOutput {
            total_hits: results.total_hits,
            hits,
        })
    }
}

// ==================== read_document ====================

/// A bounded read of a blob's Markdown extraction.
#[derive(Debug, Serialize)]
pub struct ExtractionPassage {
    /// The source blob ID; for a top-level document this is its document ID.
    pub blob_id: String,
    /// Content hash of the extraction, used when continuing at `next_offset`.
    pub extraction_hash: String,
    /// Bounded Markdown starting at `offset`.
    pub content: String,
    /// Zero-based character offset of `content` in the extraction.
    pub offset: usize,
    /// Character offset one past `content`.
    pub next_offset: usize,
    /// Total character length of the extraction.
    pub total_length: usize,
    /// Whether text exists before `offset`.
    pub has_more_before: bool,
    /// Whether text exists after `next_offset`.
    pub has_more_after: bool,
    /// Source pages covered by `content`, when the extraction maps pages.
    pub source_range: Option<SourceRange>,
    /// Blob links in this passage that can be opened with `read_resource`.
    pub resource_links: Vec<String>,
}

/// Document-reading tool over the per-run collection scope.
pub struct ReadDocument {
    state: ToolState,
}

impl ReadDocument {
    pub fn new(state: ToolState) -> Self {
        Self { state }
    }
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct ReadDocumentArgs {
    /// The document ID from a search hit.
    pub document_id: String,
    /// Zero-based character offset into the document's Markdown.
    pub offset: usize,
    /// Extraction hash from a search result or the previous read, if any.
    pub extraction_hash: Option<String>,
    /// Maximum characters to return (default 4000, hard maximum 8000).
    #[serde(default)]
    pub max_chars: Option<usize>,
}

impl Tool for ReadDocument {
    const NAME: &'static str = "read_document";
    type Args = ReadDocumentArgs;
    type Output = ExtractionPassage;
    type Error = ToolExecutionError;

    fn description(&self) -> String {
        "Read a bounded Markdown passage by document ID and zero-based character offset. When continuing a read or using a search offset, include its extraction_hash. Linked resources are listed in resource_links for read_resource.".to_string()
    }

    fn parameters(&self) -> serde_json::Value {
        args_schema::<ReadDocumentArgs>()
    }

    async fn call(
        &self,
        _context: &mut ToolContext,
        args: ReadDocumentArgs,
    ) -> Result<ExtractionPassage, ToolExecutionError> {
        let namespace_id = namespace(&self.state)?;
        let latest = self
            .state
            .storage
            .read()
            .await
            .document_extraction(namespace_id, &args.document_id)
            .await
            .map_err(infrastructure_error)?
            .ok_or_else(|| {
                ToolExecutionError::not_found(format!(
                    "no readable extraction for document {}",
                    args.document_id
                ))
            })?;
        read_passage(
            args.document_id,
            latest,
            args.extraction_hash,
            args.offset,
            args.max_chars,
        )
    }
}

fn read_passage(
    blob_id: String,
    latest: LatestExtraction,
    expected_hash: Option<String>,
    offset: usize,
    max_chars: Option<usize>,
) -> Result<ExtractionPassage, ToolExecutionError> {
    let extraction_hash = latest.hash.to_hex();
    if expected_hash.is_some_and(|hash| hash != extraction_hash) {
        return Err(ToolExecutionError::invalid_args(
            "the extraction changed; read it again from offset 0",
        ));
    }
    let max_chars = max_chars.unwrap_or(DEFAULT_READ_CHARS);
    if !(1..=MAX_READ_CHARS).contains(&max_chars) {
        return Err(ToolExecutionError::invalid_args(format!(
            "max_chars must be between 1 and {MAX_READ_CHARS}, got {max_chars}"
        )));
    }

    let extraction = latest.extraction;
    let text = &extraction.markdown;
    let total_length = text.chars().count();
    let start_byte = char_to_byte(text, offset).ok_or_else(|| {
        ToolExecutionError::invalid_args(format!(
            "offset {offset} is beyond the extraction's {total_length} characters"
        ))
    })?;
    let next_offset = offset.saturating_add(max_chars).min(total_length);
    let end_byte = char_to_byte(text, next_offset).expect("offset is within character count");
    let links = extraction.resource_links(start_byte, end_byte);

    Ok(ExtractionPassage {
        blob_id,
        extraction_hash,
        content: text[start_byte..end_byte].to_string(),
        offset,
        next_offset,
        total_length,
        has_more_before: offset > 0,
        has_more_after: next_offset < total_length,
        source_range: extraction.source_range(start_byte, end_byte),
        resource_links: links.iter().map(|hash| format!("blob:{hash}")).collect(),
    })
}

/// Follow a resource link in the conversation's collection.
pub struct ReadResource {
    state: ToolState,
}

impl ReadResource {
    /// Create a collection-scoped resource-reading tool.
    pub fn new(state: ToolState) -> Self {
        Self { state }
    }
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct ReadResourceArgs {
    /// The exact blob link from `resource_links` in a read result.
    pub link: String,
    /// Zero-based character offset when continuing a Markdown read.
    pub offset: Option<usize>,
    /// Extraction hash from the previous read, if any.
    pub extraction_hash: Option<String>,
    /// Maximum characters for a Markdown read (default 4000, maximum 8000).
    pub max_chars: Option<usize>,
}

impl Tool for ReadResource {
    const NAME: &'static str = "read_resource";
    type Args = ReadResourceArgs;
    type Output = ToolOutput;
    type Error = ToolExecutionError;

    fn description(&self) -> String {
        "Follow a link from resource_links. Returns an image if the model supports it, otherwise the resource's latest Markdown extraction. Markdown results can link to more resources.".to_string()
    }

    fn parameters(&self) -> serde_json::Value {
        args_schema::<ReadResourceArgs>()
    }

    async fn call(
        &self,
        _context: &mut ToolContext,
        args: ReadResourceArgs,
    ) -> Result<ToolOutput, ToolExecutionError> {
        let blob = args
            .link
            .strip_prefix("blob:")
            .and_then(|value| value.parse::<Hash>().ok())
            .ok_or_else(|| {
                ToolExecutionError::invalid_args("expected a blob link from a read result")
            })?;
        let namespace_id = namespace(&self.state)?;
        let storage = self.state.storage.read().await;
        let mime = storage
            .resource_mime(namespace_id, blob)
            .await
            .map_err(infrastructure_error)?
            .ok_or_else(|| {
                ToolExecutionError::not_found("resource not found in this collection")
            })?;
        let offset = args.offset.unwrap_or(0);
        if let Some(media_type) = image_media_type(&mime).filter(|_| {
            self.state.tool_result_images && args.extraction_hash.is_none() && offset == 0
        }) {
            if let Some((_, bytes)) = storage
                .get_resource(namespace_id, blob)
                .await
                .map_err(infrastructure_error)?
            {
                return ToolOutput::content(vec![
                    ToolResultContent::text(format!("Opened {} ({mime}).", args.link)),
                    ToolResultContent::image_base64(
                        base64::engine::general_purpose::STANDARD.encode(bytes),
                        Some(media_type),
                        None,
                    ),
                ]);
            }
        }
        let blob_id = blob.to_hex();
        let latest = storage
            .latest_extraction(namespace_id, &blob_id)
            .await
            .map_err(infrastructure_error)?
            .ok_or_else(|| {
                ToolExecutionError::not_found("no readable Markdown extraction for this resource")
            })?;
        let passage = read_passage(
            blob_id,
            latest,
            args.extraction_hash,
            offset,
            args.max_chars,
        )?;
        Ok(ToolOutput::json(
            serde_json::to_value(passage).map_err(infrastructure_error)?,
        ))
    }
}

fn image_media_type(mime: &str) -> Option<ImageMediaType> {
    match mime {
        "image/png" => Some(ImageMediaType::PNG),
        "image/jpeg" => Some(ImageMediaType::JPEG),
        "image/gif" => Some(ImageMediaType::GIF),
        "image/webp" => Some(ImageMediaType::WEBP),
        _ => None,
    }
}

// ==================== list_documents ====================

/// One document entry.
#[derive(Debug, Serialize)]
pub struct DocumentEntry {
    /// Document file name.
    pub name: String,
    /// Document ID (use with read_document / search).
    pub id: String,
    /// Total page count, when the source is paginated.
    pub page_count: Option<usize>,
}

/// Output of [`ListDocuments`].
#[derive(Debug, Serialize)]
pub struct ListDocumentsOutput {
    /// Total documents in the collection.
    pub total: usize,
    /// Number of entries included (capped at 25).
    pub shown: usize,
    /// Whether the document list was truncated.
    pub truncated: bool,
    /// Total pages across all documents, when known.
    pub total_pages: Option<usize>,
    /// Documents in the collection, sorted by name (capped at 25).
    pub documents: Vec<DocumentEntry>,
}

/// Document-listing tool over the per-run collection scope.
pub struct ListDocuments {
    state: ToolState,
}

impl ListDocuments {
    pub fn new(state: ToolState) -> Self {
        Self { state }
    }
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct ListDocumentsArgs {}

impl Tool for ListDocuments {
    const NAME: &'static str = "list_documents";
    type Args = ListDocumentsArgs;
    type Output = ListDocumentsOutput;
    type Error = ToolExecutionError;

    fn description(&self) -> String {
        "List all documents in the collection, with document IDs and page counts where known. At most 25 entries are returned; use search to find specific documents beyond that.".to_string()
    }

    fn parameters(&self) -> serde_json::Value {
        args_schema::<ListDocumentsArgs>()
    }

    async fn call(
        &self,
        _context: &mut ToolContext,
        _args: ListDocumentsArgs,
    ) -> Result<ListDocumentsOutput, ToolExecutionError> {
        let state = &self.state;
        tracing::info!("Listing documents");
        let storage = state.storage.read().await;

        let namespace_id = namespace(state)?;

        let mut documents = storage
            .list_documents(namespace_id)
            .await
            .map_err(infrastructure_error)?;
        documents.sort_by(|a, b| a.name.cmp(&b.name));

        let mut entries = Vec::with_capacity(documents.len().min(MAX_DOCS_TO_SHOW));
        let mut total_pages = None;
        for doc in &documents {
            let page_count = storage
                .page_count(namespace_id, &doc.id)
                .await
                .map_err(infrastructure_error)?;
            if let Some(pages) = page_count {
                *total_pages.get_or_insert(0) += pages;
            }
            if entries.len() < MAX_DOCS_TO_SHOW {
                entries.push(DocumentEntry {
                    page_count,
                    name: doc.name.clone(),
                    id: doc.id.clone(),
                });
            }
        }

        let total = documents.len();
        let shown = entries.len();
        let truncated = total > MAX_DOCS_TO_SHOW;

        tracing::info!(document_count = total, total_pages, "Listed documents");

        Ok(ListDocumentsOutput {
            total,
            shown,
            truncated,
            total_pages,
            documents: entries,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::DocumentToIndex;
    use crate::text::{Extraction, ParserId, SourceLocation, Unit};
    use milli::update::IndexerConfig;
    use rig::tool::{Tool, ToolContext, ToolErrorKind};

    async fn create_app() -> (tempfile::TempDir, crate::AppState) {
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
        let (state, _progress_rx) = crate::AppState::new(config).await.unwrap();
        (temp_dir, state)
    }

    async fn create_state() -> (tempfile::TempDir, ToolState) {
        let (dir, app) = create_app().await;
        (dir, ToolState::new(&app, String::new(), false))
    }

    /// Create a real collection and return its namespace ID.
    async fn create_collection(state: &ToolState, name: &str) -> String {
        let storage = state.storage.write().await;
        let (namespace_id, _) = storage.create_collection(name).await.unwrap();
        namespace_id.to_string()
    }

    /// Store a document and, when `paginated`, an extraction whose pages
    /// cover `text` up to the given end offsets. Returns the stored document
    /// id.
    async fn add_document(
        state: &ToolState,
        collection_id: &str,
        name: &str,
        text: &str,
        page_ends: Vec<usize>,
        paginated: bool,
    ) -> String {
        let namespace_id = collection_id.parse::<iroh_docs::NamespaceId>().unwrap();
        let source = format!("source-{name}");
        let storage = state.storage.read().await;
        let doc_id = storage
            .add_document(namespace_id, name, "application/pdf", source.as_bytes())
            .await
            .unwrap()
            .id;

        if paginated {
            let mut start = 0;
            let units = page_ends
                .into_iter()
                .enumerate()
                .map(|(index, end)| {
                    let spans = (start < end).then_some(start..end).into_iter().collect();
                    start = end;
                    Unit {
                        location: SourceLocation::Page(index + 1),
                        spans,
                    }
                })
                .collect();
            let extraction = Extraction {
                parser: ParserId {
                    name: "test-parser".to_string(),
                },
                markdown: text.to_string(),
                units,
                resources: Default::default(),
            };
            storage
                .write_extraction(namespace_id, &doc_id, &extraction)
                .await
                .unwrap();
        }

        doc_id
    }

    /// Index an already-stored document as a whole extraction.
    async fn index_document(state: &ToolState, collection_id: &str, document_id: &str, name: &str) {
        let namespace_id = collection_id.parse().unwrap();
        let latest = state
            .storage
            .read()
            .await
            .document_extraction(namespace_id, document_id)
            .await
            .unwrap()
            .unwrap();
        search::index_documents_batch(
            &state.search,
            &IndexerConfig::default(),
            vec![DocumentToIndex {
                id: search::document_external_id(collection_id, document_id),
                document_id: document_id.to_string(),
                document_name: name.to_string(),
                content: latest.extraction.project_text().into_text(),
                extraction_hash: latest.hash.to_hex(),
                collection_id: collection_id.to_string(),
            }],
        )
        .unwrap();
    }

    fn scope(id: &str) -> String {
        id.to_string()
    }

    async fn search(state: &ToolState, query: &str) -> Result<SearchOutput, ToolExecutionError> {
        Search::new(state.clone())
            .call(
                &mut ToolContext::new(),
                SearchArgs {
                    query: query.to_string(),
                },
            )
            .await
    }

    async fn read(
        state: &ToolState,
        document_id: &str,
        offset: usize,
        max_chars: Option<usize>,
    ) -> Result<ExtractionPassage, ToolExecutionError> {
        ReadDocument::new(state.clone())
            .call(
                &mut ToolContext::new(),
                ReadDocumentArgs {
                    document_id: document_id.to_string(),
                    extraction_hash: None,
                    offset,
                    max_chars,
                },
            )
            .await
    }

    async fn read_resource(
        state: &ToolState,
        link: &str,
    ) -> Result<ToolOutput, ToolExecutionError> {
        ReadResource::new(state.clone())
            .call(
                &mut ToolContext::new(),
                ReadResourceArgs {
                    link: link.to_owned(),
                    offset: None,
                    extraction_hash: None,
                    max_chars: None,
                },
            )
            .await
    }

    #[tokio::test]
    async fn follows_an_imported_pdf_image_on_a_synced_peer() {
        use std::time::Duration;

        let (source_dir, author) = create_app().await;
        let (namespace, _) = author
            .storage
            .read()
            .await
            .create_collection("Evidence")
            .await
            .unwrap();
        let collection = namespace.to_string();
        let pdf_path = source_dir.path().join("evidence.pdf");
        std::fs::write(
            &pdf_path,
            include_bytes!("../../tests/fixtures/resource.pdf"),
        )
        .unwrap();
        let (documents, errors) = author
            .pipeline
            .import_files(namespace, vec![pdf_path])
            .await;
        assert!(errors.is_empty(), "{errors:?}");
        let doc_id = &documents[0].id;
        let author_tools = ToolState::new(&author, collection.clone(), false);
        let passage = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let results = search(&author_tools, "Figure evidence").await.unwrap();
                if let Some(hit) = results.hits.first() {
                    let quote = hit.quote.as_ref().unwrap();
                    assert_eq!(quote.source_range, Some(SourceRange { start: 1, end: 1 }));
                    break ReadDocument::new(author_tools.clone())
                        .call(
                            &mut ToolContext::new(),
                            ReadDocumentArgs {
                                document_id: hit.document_id.clone(),
                                extraction_hash: Some(hit.extraction_hash.clone()),
                                offset: quote.offset,
                                max_chars: None,
                            },
                        )
                        .await
                        .unwrap();
                }
                tokio::time::sleep(Duration::from_millis(30)).await;
            }
        })
        .await
        .expect("PDF should be searchable");
        assert!(passage.content.starts_with("Figure evidence"));
        let [link] = passage.resource_links.as_slice() else {
            panic!("expected one image link")
        };
        assert!(passage.content.contains(link));
        let blob: Hash = link.strip_prefix("blob:").unwrap().parse().unwrap();
        assert_eq!(
            read_resource(&author_tools, link).await.unwrap_err().kind(),
            ToolErrorKind::NotFound
        );

        assert_eq!(
            read_resource(&author_tools, &format!("blob:{doc_id}"))
                .await
                .unwrap_err()
                .kind(),
            ToolErrorKind::NotFound,
            "a top-level document ID is not a resource link"
        );
        let other_collection = create_collection(&author_tools, "Other evidence").await;
        let other_tools = ToolState::new(&author, other_collection, true);
        assert_eq!(
            read_resource(&other_tools, link).await.unwrap_err().kind(),
            ToolErrorKind::NotFound,
            "a resource link cannot be followed from a different collection"
        );

        let text_for_image = |parser: &str, markdown: &str| Extraction {
            parser: ParserId {
                name: parser.to_owned(),
            },
            markdown: markdown.to_owned(),
            units: Vec::new(),
            resources: Default::default(),
        };
        let image_id = blob.to_hex();
        author
            .storage
            .read()
            .await
            .write_extraction(
                namespace,
                &image_id,
                &text_for_image("z-ocr", "First transcript"),
            )
            .await
            .unwrap();

        let ticket = author
            .storage
            .read()
            .await
            .share_collection(namespace)
            .await
            .unwrap()
            .parse()
            .unwrap();
        let (_peer_dir, peer) = create_app().await;
        peer.storage
            .read()
            .await
            .register_collection_import(&ticket)
            .await
            .unwrap();
        peer.pipeline.watch(namespace).await.unwrap();
        peer.storage
            .read()
            .await
            .start_collection_sync(&ticket)
            .await
            .unwrap();

        let peer_text = ToolState::new(&peer, collection.clone(), false);
        let peer_image = ToolState::new(&peer, collection, true);
        let sync_budget = Duration::from_secs(30);
        tokio::time::timeout(sync_budget, async {
            loop {
                if let Ok(output) = read_resource(&peer_image, link).await {
                    if let Some(image) = output.as_content().iter().find_map(|part| match part {
                        ToolResultContent::Image(image) => Some(image),
                        _ => None,
                    }) {
                        let rig::message::DocumentSourceKind::Base64(ref data) = image.data else {
                            panic!("expected an inline image")
                        };
                        let bytes = base64::engine::general_purpose::STANDARD
                            .decode(data)
                            .unwrap();
                        assert_eq!(Hash::new(&bytes), blob);
                        break;
                    }
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("the synced link should open as native media without rereading the document");
        assert_eq!(
            peer.storage
                .read()
                .await
                .count_documents(namespace)
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            read(&peer_text, doc_id, 0, None)
                .await
                .unwrap()
                .resource_links,
            passage.resource_links
        );
        let wait_for_text = async |expected: &str| {
            tokio::time::timeout(sync_budget, async {
                loop {
                    if let Ok(output) = read_resource(&peer_text, link).await {
                        if output.as_json().unwrap()["content"] == expected {
                            break;
                        }
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            })
            .await
            .expect("the newest extraction should sync and be served as Markdown");
        };
        wait_for_text("First transcript").await;
        author
            .storage
            .read()
            .await
            .write_extraction(
                namespace,
                &image_id,
                &text_for_image("a-ocr", "Updated **transcript**"),
            )
            .await
            .unwrap();
        wait_for_text("Updated **transcript**").await;
        assert_eq!(
            read(&peer_text, doc_id, 0, None)
                .await
                .unwrap()
                .extraction_hash,
            passage.extraction_hash
        );
    }

    #[tokio::test]
    async fn test_search_empty_query_returns_no_hits() {
        let (_tmp, mut state) = create_state().await;
        state.collection_id = create_collection(&state, "Empty").await;

        let out = search(&state, "").await.unwrap();
        assert!(out.hits.is_empty());
    }

    #[tokio::test]
    async fn test_search_finds_indexed_document() {
        let (_tmp, mut state) = create_state().await;
        let content = "Global temperatures are rising due to greenhouse gases.";
        let collection = create_collection(&state, "Research Papers").await;
        let document_id = add_document(
            &state,
            &collection,
            "Climate_Report.pdf",
            content,
            vec![content.len()],
            true,
        )
        .await;
        index_document(&state, &collection, &document_id, "Climate_Report.pdf").await;
        state.collection_id = scope(&collection);

        let out = search(&state, "climate temperatures").await.unwrap();

        assert!(!out.hits.is_empty());
        let hit = &out.hits[0];
        assert_eq!(hit.document_name, "Climate_Report.pdf");
        assert_eq!(hit.document_id, document_id);
        assert!(!hit.partially_indexed);
        assert!(hit.score > 0.0);
        let excerpt = hit.excerpt.as_ref().expect("content match has an excerpt");
        assert!(excerpt.content.to_lowercase().contains("temperatures"));
        assert_eq!(excerpt.source_range.as_ref().unwrap().start, 1);
        let quote = hit.quote.as_ref().expect("content match has a quote");
        assert_eq!(quote.content, "temperatures");
        assert_eq!(
            quote.offset,
            content[..content.find("temperatures").unwrap()]
                .chars()
                .count()
        );
        assert_eq!(
            quote.next_offset,
            quote.offset + "temperatures".chars().count()
        );
        assert_eq!(quote.source_range, Some(SourceRange { start: 1, end: 1 }));
    }

    #[tokio::test]
    async fn test_search_quote_is_the_exact_first_content_match_with_its_pages() {
        let (_tmp, mut state) = create_state().await;
        let page_one = format!("{}end of page one.\n", "filler words ".repeat(12));
        let page_two = "The unique needle appears here.\n";
        let page_three = "Closing page three.";
        let content = format!("{page_one}{page_two}{page_three}");
        let page_ends = vec![
            page_one.len(),
            page_one.len() + page_two.len(),
            content.len(),
        ];
        let collection = create_collection(&state, "Paged").await;
        let document_id =
            add_document(&state, &collection, "Paged.pdf", &content, page_ends, true).await;
        index_document(&state, &collection, &document_id, "Paged.pdf").await;
        state.collection_id = scope(&collection);

        let out = search(&state, "needle").await.unwrap();

        let hit = &out.hits[0];
        let quote = hit.quote.as_ref().expect("content match has a quote");
        assert_eq!(quote.content, "needle");
        assert_eq!(
            quote.offset,
            content[..content.find("needle").unwrap()].chars().count()
        );
        assert_eq!(quote.next_offset, quote.offset + "needle".chars().count());
        assert_eq!(quote.source_range, Some(SourceRange { start: 2, end: 2 }));

        let excerpt = hit.excerpt.as_ref().expect("content match has an excerpt");
        assert!(excerpt.content.contains("needle"));
        assert_eq!(
            excerpt.source_range,
            Some(SourceRange { start: 1, end: 3 }),
            "the excerpt keeps its own, wider source range"
        );
    }

    #[tokio::test]
    async fn test_search_filename_only_hit_has_no_excerpt() {
        let (_tmp, mut state) = create_state().await;
        let collection = create_collection(&state, "Names").await;
        let document_id = add_document(
            &state,
            &collection,
            "Budget_Report.pdf",
            "Annual figures.",
            vec![14],
            true,
        )
        .await;
        index_document(&state, &collection, &document_id, "Budget_Report.pdf").await;
        state.collection_id = scope(&collection);

        let out = search(&state, "Budget_Report").await.unwrap();
        assert_eq!(out.hits.len(), 1);
        assert!(out.hits[0].excerpt.is_none());
        assert!(out.hits[0].quote.is_none());
    }

    #[tokio::test]
    async fn test_search_filters_by_collection() {
        let (_tmp, mut state) = create_state().await;
        let research = create_collection(&state, "Research").await;
        let finance = create_collection(&state, "Finance").await;
        let research_content = "Scientific research on climate change.";
        let finance_content = "Financial analysis for climate initiatives.";
        let research_id = add_document(
            &state,
            &research,
            "Research_Paper.pdf",
            research_content,
            vec![research_content.len()],
            true,
        )
        .await;
        let finance_id = add_document(
            &state,
            &finance,
            "Finance_Report.pdf",
            finance_content,
            vec![finance_content.len()],
            true,
        )
        .await;
        index_document(&state, &research, &research_id, "Research_Paper.pdf").await;
        index_document(&state, &finance, &finance_id, "Finance_Report.pdf").await;
        state.collection_id = scope(&research);

        let out = search(&state, "climate").await.unwrap();

        let names: Vec<&str> = out.hits.iter().map(|h| h.document_name.as_str()).collect();
        assert!(names.contains(&"Research_Paper.pdf"));
        assert!(!names.contains(&"Finance_Report.pdf"));
    }

    #[tokio::test]
    async fn test_search_excerpt_is_bounded() {
        let (_tmp, mut state) = create_state().await;
        let long_content = "climate research findings ".repeat(30);
        let collection = create_collection(&state, "Long Docs").await;
        let document_id = add_document(
            &state,
            &collection,
            "Long.pdf",
            &long_content,
            vec![long_content.len()],
            true,
        )
        .await;
        index_document(&state, &collection, &document_id, "Long.pdf").await;
        state.collection_id = scope(&collection);

        let out = search(&state, "climate").await.unwrap();

        let excerpt = out.hits[0].excerpt.as_ref().unwrap();
        assert!(excerpt.content.chars().count() <= 500);
        assert_eq!(excerpt.total_length, long_content.chars().count());
        assert_eq!(
            excerpt.content.chars().count(),
            excerpt.next_offset - excerpt.offset
        );
    }

    #[tokio::test]
    async fn test_read_document_success() {
        let (_tmp, mut state) = create_state().await;
        let collection = create_collection(&state, "Documents").await;
        let content = "This is the content of the document with important information.";
        let document_id = add_document(
            &state,
            &collection,
            "Test_Document.pdf",
            content,
            vec![content.len()],
            true,
        )
        .await;
        state.collection_id = scope(&collection);

        let out = read(&state, &document_id, 0, None).await.unwrap();

        assert_eq!(out.blob_id, document_id);
        assert_eq!(out.content, content);
        assert_eq!(out.offset, 0);
        assert_eq!(out.next_offset, content.chars().count());
        assert_eq!(out.total_length, content.chars().count());
        assert!(!out.has_more_before);
        assert!(!out.has_more_after);
        assert_eq!(out.source_range.as_ref().unwrap().start, 1);
    }

    #[tokio::test]
    async fn test_read_document_uses_latest_extraction() {
        let (_tmp, mut state) = create_state().await;
        let collection = create_collection(&state, "Latest").await;
        let document_id = add_document(
            &state,
            &collection,
            "Latest.pdf",
            "older extraction",
            vec![16],
            true,
        )
        .await;
        state.collection_id = scope(&collection);
        let first = read(&state, &document_id, 0, Some(5)).await.unwrap();
        let namespace_id = collection.parse::<iroh_docs::NamespaceId>().unwrap();
        let latest = Extraction {
            parser: ParserId {
                name: "latest-parser".to_string(),
            },
            markdown: "latest extraction".to_string(),
            units: Vec::new(),
            resources: Default::default(),
        };
        {
            let storage = state.storage.read().await;
            storage
                .write_extraction(namespace_id, &document_id, &latest)
                .await
                .unwrap();
        }
        let stale = ReadDocument::new(state.clone())
            .call(
                &mut ToolContext::new(),
                ReadDocumentArgs {
                    document_id: document_id.clone(),
                    extraction_hash: Some(first.extraction_hash),
                    offset: first.next_offset,
                    max_chars: None,
                },
            )
            .await
            .unwrap_err();
        assert_eq!(stale.kind(), ToolErrorKind::InvalidArgs);

        let out = read(&state, &document_id, 0, None).await.unwrap();
        assert_eq!(out.content, "latest extraction");
    }

    #[tokio::test]
    async fn test_read_document_honours_max_chars_and_char_offsets() {
        let (_tmp, mut state) = create_state().await;
        let collection = create_collection(&state, "Unicode").await;
        let content = "日本a語b";
        let document_id = add_document(
            &state,
            &collection,
            "Unicode.pdf",
            content,
            vec![content.len()],
            true,
        )
        .await;
        state.collection_id = scope(&collection);

        let out = read(&state, &document_id, 2, Some(2)).await.unwrap();

        assert_eq!(out.content, "a語");
        assert_eq!(out.offset, 2);
        assert_eq!(out.next_offset, 4);
        assert_eq!(out.total_length, 5);
        assert!(out.has_more_before);
        assert!(out.has_more_after);
    }

    #[tokio::test]
    async fn test_read_document_reports_cross_page_range() {
        let (_tmp, mut state) = create_state().await;
        let collection = create_collection(&state, "Paged").await;
        let document_id = add_document(
            &state,
            &collection,
            "Paged.pdf",
            "0123456789",
            vec![4, 8, 10],
            true,
        )
        .await;
        state.collection_id = scope(&collection);

        let out = read(&state, &document_id, 3, Some(3)).await.unwrap();

        assert_eq!(out.content, "345");
        let range = out.source_range.expect("cross-page source range");
        assert_eq!((range.start, range.end), (1, 2));
    }

    #[tokio::test]
    async fn test_read_document_rejects_invalid_arguments() {
        let (_tmp, mut state) = create_state().await;
        let collection = create_collection(&state, "Invalid").await;
        let document_id =
            add_document(&state, &collection, "Short.pdf", "short", vec![5], true).await;
        state.collection_id = scope(&collection);

        let err = read(&state, &document_id, 99, None).await.unwrap_err();
        assert_eq!(err.kind(), ToolErrorKind::InvalidArgs);
        assert!(err.to_string().contains("99"));

        let err = read(&state, &document_id, 0, Some(0)).await.unwrap_err();
        assert_eq!(err.kind(), ToolErrorKind::InvalidArgs);

        let err = read(&state, &document_id, 0, Some(8001)).await.unwrap_err();
        assert_eq!(err.kind(), ToolErrorKind::InvalidArgs);
    }

    #[tokio::test]
    async fn test_read_document_empty_extraction() {
        let (_tmp, mut state) = create_state().await;
        let collection = create_collection(&state, "Empty Extraction").await;
        let document_id = add_document(&state, &collection, "Empty.pdf", "", vec![0], true).await;
        state.collection_id = scope(&collection);

        let out = read(&state, &document_id, 0, None).await.unwrap();

        assert_eq!(out.content, "");
        assert_eq!(out.total_length, 0);
        assert_eq!(out.next_offset, 0);
        assert!(!out.has_more_before);
        assert!(!out.has_more_after);
        assert!(out.source_range.is_none());
    }

    #[tokio::test]
    async fn test_read_document_rejects_extraction_outside_scope() {
        let (_tmp, mut state) = create_state().await;
        let collection = create_collection(&state, "Owned").await;
        let document_id = add_document(
            &state,
            &collection,
            "Owned.pdf",
            "owned content",
            Vec::new(),
            false,
        )
        .await;
        let other = create_collection(&state, "Other").await;
        state.collection_id = scope(&other);

        let err = read(&state, &document_id, 0, None).await.unwrap_err();
        assert_eq!(err.kind(), ToolErrorKind::NotFound);
        assert!(err.to_string().contains(&document_id));
    }

    #[tokio::test]
    async fn test_deleted_documents_are_hidden_from_search_and_read_document() {
        let (_tmp, mut state) = create_state().await;
        let collection = create_collection(&state, "Reversible").await;
        let namespace_id = collection.parse::<iroh_docs::NamespaceId>().unwrap();
        let active_content = "climate temperatures rising over land";
        let deleted_content = "climate temperatures recorded at sea";
        let active_id = add_document(
            &state,
            &collection,
            "Active.pdf",
            active_content,
            vec![active_content.len()],
            true,
        )
        .await;
        let deleted_id = add_document(
            &state,
            &collection,
            "Deleted.pdf",
            deleted_content,
            vec![deleted_content.len()],
            true,
        )
        .await;
        index_document(&state, &collection, &active_id, "Active.pdf").await;
        index_document(&state, &collection, &deleted_id, "Deleted.pdf").await;
        state.collection_id = scope(&collection);

        state
            .storage
            .read()
            .await
            .delete_document(namespace_id, &deleted_id)
            .await
            .unwrap();

        // The deleted document's index record is still present here; the
        // tools must hide it before reconciliation evicts it.
        let deleted_record = search::document_external_id(&collection, &deleted_id);
        assert!(
            search::get_indexed_document_by_external_id(&state.search, &deleted_record)
                .unwrap()
                .is_some()
        );

        let out = search(&state, "climate").await.unwrap();
        assert_eq!(out.hits.len(), 1);
        assert_eq!(out.hits[0].document_id, active_id);
        assert!(!out.hits.iter().any(|hit| hit.document_id == deleted_id));

        let err = read(&state, &deleted_id, 0, None).await.unwrap_err();
        assert_eq!(err.kind(), ToolErrorKind::NotFound);

        state
            .storage
            .read()
            .await
            .undelete_document(namespace_id, &deleted_id)
            .await
            .unwrap();

        let out = search(&state, "climate").await.unwrap();
        assert_eq!(out.total_hits, 2);
        let ids: Vec<&str> = out
            .hits
            .iter()
            .map(|hit| hit.document_id.as_str())
            .collect();
        assert!(ids.contains(&deleted_id.as_str()));

        let out = read(&state, &deleted_id, 0, None).await.unwrap();
        assert!(out.content.contains("recorded at sea"));
    }

    #[tokio::test]
    async fn test_list_documents_rejects_invalid_collection_id() {
        let (_tmp, mut state) = create_state().await;
        state.collection_id = scope("not-a-namespace-id");

        let err = ListDocuments::new(state)
            .call(&mut ToolContext::new(), ListDocumentsArgs {})
            .await
            .unwrap_err();

        assert_eq!(err.kind(), ToolErrorKind::InvalidArgs);
        assert!(err.to_string().contains("not-a-namespace-id"));
    }

    #[tokio::test]
    async fn test_list_documents_with_valid_scope() {
        let (_tmp, mut state) = create_state().await;
        let namespace_id = {
            let storage = state.storage.write().await;
            storage
                .create_collection("Empty Collection")
                .await
                .unwrap()
                .0
        };
        state.collection_id = scope(&namespace_id.to_string());

        let out = ListDocuments::new(state)
            .call(&mut ToolContext::new(), ListDocumentsArgs {})
            .await
            .unwrap();

        assert_eq!(out.total, 0);
        assert!(out.documents.is_empty());
    }

    #[tokio::test]
    async fn test_list_documents_reports_page_counts() {
        let (_tmp, mut state) = create_state().await;
        let collection = create_collection(&state, "Paged").await;
        add_document(
            &state,
            &collection,
            "Paged.pdf",
            "0123456789",
            vec![4, 8, 10],
            true,
        )
        .await;
        add_document(
            &state,
            &collection,
            "Unknown.pdf",
            "no extraction",
            Vec::new(),
            false,
        )
        .await;
        state.collection_id = scope(&collection);

        let out = ListDocuments::new(state)
            .call(&mut ToolContext::new(), ListDocumentsArgs {})
            .await
            .unwrap();

        assert_eq!(out.total, 2);
        assert_eq!(out.total_pages, Some(3));
        let documents = &out.documents;
        assert_eq!(documents.len(), 2);
        assert_eq!(documents[0].name, "Paged.pdf");
        assert_eq!(documents[0].page_count, Some(3));
        assert_eq!(documents[1].name, "Unknown.pdf");
        assert_eq!(documents[1].page_count, None);
    }

    #[tokio::test]
    async fn tool_definitions_declare_required_params() {
        let (_tmp, state) = create_state().await;
        assert_eq!(
            Search::new(state.clone()).parameters()["required"],
            serde_json::json!(["query"])
        );

        assert_eq!(
            ReadDocument::new(state.clone()).parameters()["required"],
            serde_json::json!(["document_id", "offset"])
        );
    }
}
