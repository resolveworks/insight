//! Source tools for the Insight agent.
//!
//! Each tool implements rig's [`Tool`](rig::tool::Tool) trait with typed
//! arguments and model-facing JSON schemas. Sources are addressed by
//! `blob:<hash>` references across reads, search results, listings and the
//! Markdown links inside extractions.
//!
//! Each tool owns a clone of its per-run [`ToolState`]. Rig's tool context is
//! reserved for serializable values, while the search index and iroh storage
//! are live handles shared with the rest of the app.
//!
//! Outputs are typed serializable structs; errors are
//! [`ToolExecutionError`] with precise kinds (e.g. `not_found`) so the runtime
//! can classify outcomes and the model receives safe, actionable feedback.

use std::sync::Arc;

use iroh_blobs::Hash;
use rig::message::{ImageMediaType, ToolResultContent};
use rig::tool::{Tool, ToolContext, ToolExecutionError, ToolOutput};
use rig_core::tool::args_schema;
use serde::{Deserialize, Serialize};
use tokio::sync::RwLock;

use crate::extraction::{char_to_byte, SourceRange};
use crate::search;
use crate::storage::{LatestExtraction, Storage};

/// Per-run state shared by the source tools.
#[derive(Clone)]
pub struct ToolState {
    /// milli search index (shared for reads; LMDB handles concurrency)
    pub search: Arc<milli::Index>,
    /// iroh storage, read-locked during tool calls
    pub storage: Arc<RwLock<Storage>>,
    /// The conversation's collection: the only collection the tools cover.
    pub collection_id: String,
    native_images: bool,
}

impl ToolState {
    /// Build collection-scoped tool state for one model run.
    pub fn new(state: &crate::AppState, collection_id: String, native_images: bool) -> Self {
        Self {
            search: state.search.clone(),
            storage: state.storage.clone(),
            collection_id,
            native_images,
        }
    }
}

/// Maximum number of sources returned by [`Search`].
const SEARCH_LIMIT: usize = 15;
/// Maximum characters read by [`Read`] when `max_chars` is omitted.
const DEFAULT_READ_CHARS: usize = 4_000;
/// Hard cap on characters returned by [`Read`].
const MAX_READ_CHARS: usize = 8_000;
/// Maximum source entries shown by [`ListSources`].
const MAX_SOURCES_TO_SHOW: usize = 25;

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

/// Parse a `blob:<hash>` source reference.
fn source_hash(source: &str) -> Result<Hash, ToolExecutionError> {
    source
        .strip_prefix("blob:")
        .and_then(|value| value.parse::<Hash>().ok())
        .ok_or_else(|| {
            ToolExecutionError::invalid_args(format!(
                "source {source} is not a blob source reference"
            ))
        })
}

/// Render a source id as the reference tools and Markdown links use.
fn source_ref(source_id: &str) -> String {
    format!("blob:{source_id}")
}

/// Whether a source's MIME type is eligible to be a native image.
///
/// Only image types and generic byte streams load their bytes for sniffing;
/// text, audio, video and known document formats never do.
fn may_be_native_image(mime: &str) -> bool {
    mime.starts_with("image/") || mime == "application/octet-stream"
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

/// One ranked source search hit.
#[derive(Debug, Serialize)]
pub struct SearchHitResult {
    /// Source reference (`blob:<hash>`) to pass to `read`.
    pub source: String,
    /// Name of the matched source.
    pub source_name: String,
    /// Whether part of the source is outside the search index's coverage.
    pub partially_indexed: bool,
    /// Excerpt around the content match; `None` for a filename-only match.
    pub excerpt: Option<SearchExcerptResult>,
    /// Exact first content match; `None` for a filename-only match. The
    /// content can be reused verbatim as the source search query.
    pub quote: Option<SearchQuoteResult>,
    /// Relevance score.
    pub score: f64,
}

/// Output of [`Search`].
#[derive(Debug, Serialize)]
pub struct SearchOutput {
    /// Total number of matching sources before the limit.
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
        "Keyword full-text search over whole sources in the collection. Returns up to 15 ranked sources with source references and an optional excerpt around the matching text. Use read with the source and excerpt offset to read further.".to_string()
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
            let Some(root) = storage
                .get_root(namespace_id, &hit.document_id)
                .await
                .map_err(infrastructure_error)?
            else {
                continue;
            };
            let Some(latest) = storage
                .latest_extraction(namespace_id, &hit.document_id)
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
                source: source_ref(&root.id),
                source_name: root.name,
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

// ==================== read ====================

/// A bounded read of a source's latest Markdown extraction.
#[derive(Debug, Serialize)]
pub struct Passage {
    /// The source reference (`blob:<hash>`) this passage belongs to.
    pub source: String,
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
    /// Source references linked from this passage.
    pub links: Vec<String>,
}

/// Source-reading tool over the per-run collection scope.
pub struct Read {
    state: ToolState,
}

impl Read {
    pub fn new(state: ToolState) -> Self {
        Self { state }
    }
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct ReadArgs {
    /// The source reference from a search hit, listing or Markdown link.
    pub source: String,
    /// Zero-based character offset into the latest Markdown extraction. Omit
    /// to open the original source instead.
    pub offset: Option<usize>,
    /// Maximum characters to return (default 4000, hard maximum 8000).
    pub max_chars: Option<usize>,
}

impl Tool for Read {
    const NAME: &'static str = "read";
    type Args = ReadArgs;
    type Output = ToolOutput;
    type Error = ToolExecutionError;

    fn description(&self) -> String {
        "Open a source by its source reference. Without offset, returns the original image when the model supports it, otherwise the source's latest Markdown extraction from the start. With an offset, returns a bounded Markdown passage from the latest extraction. Markdown passages link to more sources in `links`.".to_string()
    }

    fn parameters(&self) -> serde_json::Value {
        args_schema::<ReadArgs>()
    }

    async fn call(
        &self,
        _context: &mut ToolContext,
        args: ReadArgs,
    ) -> Result<ToolOutput, ToolExecutionError> {
        let hash = source_hash(&args.source)?;
        let source_id = hash.to_hex();
        let namespace_id = namespace(&self.state)?;
        let storage = self.state.storage.read().await;
        let source = storage
            .source(namespace_id, &source_id)
            .await
            .map_err(infrastructure_error)?
            .ok_or_else(|| {
                ToolExecutionError::not_found(format!(
                    "source {} not found in this collection",
                    args.source
                ))
            })?;

        if args.offset.is_none() && self.state.native_images && may_be_native_image(&source.mime) {
            if let Some(bytes) = storage
                .source_bytes(namespace_id, &source_id)
                .await
                .map_err(infrastructure_error)?
            {
                if let Some(media_type) = ImageMediaType::sniff(&bytes) {
                    return ToolOutput::content(vec![
                        ToolResultContent::text(format!(
                            "Opened {} ({}).",
                            args.source, source.mime
                        )),
                        ToolResultContent::image_raw(bytes, Some(media_type), None),
                    ]);
                }
            }
        }

        let offset = args.offset.unwrap_or(0);
        let latest = storage
            .latest_extraction(namespace_id, &source_id)
            .await
            .map_err(infrastructure_error)?
            .ok_or_else(|| {
                ToolExecutionError::not_found(format!(
                    "no readable Markdown extraction for source {}",
                    args.source
                ))
            })?;
        let passage = read_passage(source_id, latest, offset, args.max_chars)?;
        Ok(ToolOutput::json(
            serde_json::to_value(passage).map_err(infrastructure_error)?,
        ))
    }
}

fn read_passage(
    source_id: String,
    latest: LatestExtraction,
    offset: usize,
    max_chars: Option<usize>,
) -> Result<Passage, ToolExecutionError> {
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
    let links = extraction.links_in(start_byte, end_byte);

    Ok(Passage {
        source: source_ref(&source_id),
        content: text[start_byte..end_byte].to_string(),
        offset,
        next_offset,
        total_length,
        has_more_before: offset > 0,
        has_more_after: next_offset < total_length,
        source_range: extraction.source_range(start_byte, end_byte),
        links: links
            .iter()
            .map(|hash| source_ref(&hash.to_hex()))
            .collect(),
    })
}

// ==================== list_sources ====================

/// One directly added source entry.
#[derive(Debug, Serialize)]
pub struct SourceEntry {
    /// Source file name.
    pub name: String,
    /// Source reference (`blob:<hash>`) to pass to `read` or `search`.
    pub source: String,
    /// Total page count, when the source is paginated.
    pub page_count: Option<usize>,
}

/// Output of [`ListSources`].
#[derive(Debug, Serialize)]
pub struct ListSourcesOutput {
    /// Total sources added directly to the collection.
    pub total: usize,
    /// Number of entries included (capped at 25).
    pub shown: usize,
    /// Whether the source list was truncated.
    pub truncated: bool,
    /// Total pages across all sources, when known.
    pub total_pages: Option<usize>,
    /// Sources in the collection, sorted by name (capped at 25).
    pub sources: Vec<SourceEntry>,
}

/// Source-listing tool over the per-run collection scope.
pub struct ListSources {
    state: ToolState,
}

impl ListSources {
    pub fn new(state: ToolState) -> Self {
        Self { state }
    }
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct ListSourcesArgs {}

impl Tool for ListSources {
    const NAME: &'static str = "list_sources";
    type Args = ListSourcesArgs;
    type Output = ListSourcesOutput;
    type Error = ToolExecutionError;

    fn description(&self) -> String {
        "List sources added directly to the collection, with source references and page counts where known. At most 25 entries are returned; use search to find specific sources beyond that.".to_string()
    }

    fn parameters(&self) -> serde_json::Value {
        args_schema::<ListSourcesArgs>()
    }

    async fn call(
        &self,
        _context: &mut ToolContext,
        _args: ListSourcesArgs,
    ) -> Result<ListSourcesOutput, ToolExecutionError> {
        let state = &self.state;
        tracing::info!("Listing sources");
        let storage = state.storage.read().await;

        let namespace_id = namespace(state)?;

        let mut roots = storage
            .list_roots_with_page_counts(namespace_id)
            .await
            .map_err(infrastructure_error)?;
        roots.sort_by(|(a, _), (b, _)| a.name.cmp(&b.name));

        let mut entries = Vec::with_capacity(roots.len().min(MAX_SOURCES_TO_SHOW));
        let mut total_pages = None;
        for (root, page_count) in &roots {
            if let Some(pages) = page_count {
                *total_pages.get_or_insert(0) += pages;
            }
            if entries.len() < MAX_SOURCES_TO_SHOW {
                entries.push(SourceEntry {
                    name: root.name.clone(),
                    source: source_ref(&root.id),
                    page_count: *page_count,
                });
            }
        }

        let total = roots.len();
        let shown = entries.len();
        let truncated = total > MAX_SOURCES_TO_SHOW;

        tracing::info!(source_count = total, total_pages, "Listed sources");

        Ok(ListSourcesOutput {
            total,
            shown,
            truncated,
            total_pages,
            sources: entries,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extraction::{Extraction, ParserId, SourceLocation, Unit};
    use crate::search::DocumentToIndex;
    use crate::storage::CommitOutcome;
    use milli::update::IndexerConfig;
    use rig::message::DocumentSourceKind;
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

    /// Store a source and, when `paginated`, an extraction whose pages
    /// cover `text` up to the given end offsets. Returns the source id.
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
        let root = storage
            .add_root(namespace_id, name, "application/pdf", source.as_bytes())
            .await
            .unwrap();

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
            let extraction = extraction(text, units);
            assert_eq!(
                storage
                    .commit_extraction(namespace_id, &root.id, &extraction)
                    .await
                    .unwrap(),
                CommitOutcome::Written
            );
        }

        root.id
    }

    /// Store one source with no extraction.
    async fn add_source(
        state: &ToolState,
        collection_id: &str,
        name: &str,
        mime: &str,
        bytes: &[u8],
    ) -> String {
        let namespace_id = collection_id.parse::<iroh_docs::NamespaceId>().unwrap();
        state
            .storage
            .read()
            .await
            .add_root(namespace_id, name, mime, bytes)
            .await
            .unwrap()
            .id
    }

    fn extraction(text: &str, units: Vec<Unit>) -> Extraction {
        Extraction {
            parser: ParserId {
                name: "test-parser".to_string(),
            },
            markdown: text.to_string(),
            units,
            links: Default::default(),
        }
    }

    /// Index an already-stored source as a whole extraction.
    async fn index_document(state: &ToolState, collection_id: &str, source_id: &str, name: &str) {
        let namespace_id = collection_id.parse().unwrap();
        let latest = state
            .storage
            .read()
            .await
            .latest_extraction(namespace_id, source_id)
            .await
            .unwrap()
            .unwrap();
        search::index_documents_batch(
            &state.search,
            &IndexerConfig::default(),
            vec![DocumentToIndex {
                id: search::document_external_id(collection_id, source_id),
                document_id: source_id.to_string(),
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

    async fn read_source(
        state: &ToolState,
        source: &str,
        offset: Option<usize>,
        max_chars: Option<usize>,
    ) -> Result<ToolOutput, ToolExecutionError> {
        Read::new(state.clone())
            .call(
                &mut ToolContext::new(),
                ReadArgs {
                    source: source.to_string(),
                    offset,
                    max_chars,
                },
            )
            .await
    }

    fn passage(output: &ToolOutput) -> &serde_json::Value {
        output
            .as_json()
            .expect("expected a Markdown passage, not native content")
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
        let first_passage = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let results = search(&author_tools, "Figure evidence").await.unwrap();
                if let Some(hit) = results.hits.first() {
                    let quote = hit.quote.as_ref().unwrap();
                    assert_eq!(quote.source_range, Some(SourceRange { start: 1, end: 1 }));
                    let output = read_source(&author_tools, &hit.source, Some(quote.offset), None)
                        .await
                        .unwrap();
                    break passage(&output).clone();
                }
                tokio::time::sleep(Duration::from_millis(30)).await;
            }
        })
        .await
        .expect("PDF should be searchable");
        assert!(first_passage["content"]
            .as_str()
            .unwrap()
            .starts_with("Figure evidence"));
        let links = first_passage["links"].as_array().unwrap();
        let [link] = links.as_slice() else {
            panic!("expected one image link")
        };
        let link = link.as_str().unwrap();
        assert!(first_passage["content"].as_str().unwrap().contains(link));
        let blob: Hash = link.strip_prefix("blob:").unwrap().parse().unwrap();
        assert_eq!(
            read_source(&author_tools, link, None, None)
                .await
                .unwrap_err()
                .kind(),
            ToolErrorKind::NotFound
        );
        let other_collection = create_collection(&author_tools, "Other evidence").await;
        let other_tools = ToolState::new(&author, other_collection, true);
        assert_eq!(
            read_source(&other_tools, link, None, None)
                .await
                .unwrap_err()
                .kind(),
            ToolErrorKind::NotFound,
            "a source link cannot be followed from a different collection"
        );

        let image_id = blob.to_hex();
        author
            .storage
            .read()
            .await
            .commit_extraction(
                namespace,
                &image_id,
                &extraction("First transcript", Vec::new()),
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
        let peer_image = ToolState::new(&peer, collection.clone(), true);
        let sync_budget = Duration::from_secs(30);
        tokio::time::timeout(sync_budget, async {
            loop {
                if let Ok(output) = read_source(&peer_image, link, None, None).await {
                    if let Some(bytes) = image_bytes(&output) {
                        assert_eq!(Hash::new(bytes), blob);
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
                .count_roots(namespace)
                .await
                .unwrap(),
            1
        );
        let source = source_ref(doc_id);
        let peer_passage = read_source(&peer_text, &source, Some(0), None)
            .await
            .unwrap();
        assert_eq!(
            passage(&peer_passage)["links"].as_array().unwrap(),
            first_passage["links"].as_array().unwrap()
        );
        let wait_for_text = async |expected: &str| {
            tokio::time::timeout(sync_budget, async {
                loop {
                    if let Ok(output) = read_source(&peer_text, link, None, None).await {
                        if passage(&output)["content"] == expected {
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
            .commit_extraction(
                namespace,
                &image_id,
                &extraction("Updated **transcript**", Vec::new()),
            )
            .await
            .unwrap();
        wait_for_text("Updated **transcript**").await;
    }

    #[tokio::test]
    async fn test_search_empty_query_returns_no_hits() {
        let (_tmp, mut state) = create_state().await;
        state.collection_id = create_collection(&state, "Empty").await;

        let out = search(&state, "").await.unwrap();
        assert!(out.hits.is_empty());
    }

    #[tokio::test]
    async fn test_search_finds_indexed_source() {
        let (_tmp, mut state) = create_state().await;
        let content = "Global temperatures are rising due to greenhouse gases.";
        let collection = create_collection(&state, "Research Papers").await;
        let source_id = add_document(
            &state,
            &collection,
            "Climate_Report.pdf",
            content,
            vec![content.len()],
            true,
        )
        .await;
        index_document(&state, &collection, &source_id, "Climate_Report.pdf").await;
        state.collection_id = scope(&collection);

        let out = search(&state, "climate temperatures").await.unwrap();

        assert!(!out.hits.is_empty());
        let hit = &out.hits[0];
        assert_eq!(hit.source_name, "Climate_Report.pdf");
        assert_eq!(hit.source, source_ref(&source_id));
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

        let output = read_source(&state, &hit.source, Some(excerpt.offset), None)
            .await
            .unwrap();
        assert!(passage(&output)["content"]
            .as_str()
            .unwrap()
            .to_lowercase()
            .contains("temperatures"));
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
        let source_id =
            add_document(&state, &collection, "Paged.pdf", &content, page_ends, true).await;
        index_document(&state, &collection, &source_id, "Paged.pdf").await;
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
        let source_id = add_document(
            &state,
            &collection,
            "Budget_Report.pdf",
            "Annual figures.",
            vec![14],
            true,
        )
        .await;
        index_document(&state, &collection, &source_id, "Budget_Report.pdf").await;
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

        let names: Vec<&str> = out.hits.iter().map(|h| h.source_name.as_str()).collect();
        assert!(names.contains(&"Research_Paper.pdf"));
        assert!(!names.contains(&"Finance_Report.pdf"));
    }

    #[tokio::test]
    async fn test_search_excerpt_is_bounded() {
        let (_tmp, mut state) = create_state().await;
        let long_content = "climate research findings ".repeat(30);
        let collection = create_collection(&state, "Long Docs").await;
        let source_id = add_document(
            &state,
            &collection,
            "Long.pdf",
            &long_content,
            vec![long_content.len()],
            true,
        )
        .await;
        index_document(&state, &collection, &source_id, "Long.pdf").await;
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
    async fn test_read_source_success() {
        let (_tmp, mut state) = create_state().await;
        let collection = create_collection(&state, "Documents").await;
        let content = "This is the content of the document with important information.";
        let source_id = add_document(
            &state,
            &collection,
            "Test_Document.pdf",
            content,
            vec![content.len()],
            true,
        )
        .await;
        state.collection_id = scope(&collection);

        let output = read_source(&state, &source_ref(&source_id), None, None)
            .await
            .unwrap();
        let out = passage(&output);

        assert_eq!(out["source"], source_ref(&source_id));
        assert_eq!(out["content"], content);
        assert_eq!(out["offset"], 0);
        assert_eq!(out["next_offset"], content.chars().count());
        assert_eq!(out["total_length"], content.chars().count());
        assert_eq!(out["has_more_before"], false);
        assert_eq!(out["has_more_after"], false);
        assert_eq!(out["source_range"]["start"], 1);
    }

    #[tokio::test]
    async fn test_read_source_opens_native_images_only_without_an_offset() {
        let (_tmp, app) = create_app().await;
        let mut state = ToolState::new(&app, String::new(), true);
        let collection = create_collection(&state, "Images").await;
        let bytes = b"\x89PNG\r\n\x1a\nnot-a-real-png";
        let source_id = add_source(&state, &collection, "scan.png", "image/png", bytes).await;
        let namespace_id = collection.parse::<iroh_docs::NamespaceId>().unwrap();
        state
            .storage
            .read()
            .await
            .commit_extraction(
                namespace_id,
                &source_id,
                &extraction("A scanned page transcript.", Vec::new()),
            )
            .await
            .unwrap();
        state.collection_id = scope(&collection);
        let source = source_ref(&source_id);

        let native = read_source(&state, &source, None, None).await.unwrap();
        assert_eq!(image_bytes(&native), Some(bytes.as_slice()));

        let passage_output = read_source(&state, &source, Some(0), None).await.unwrap();
        assert!(image_bytes(&passage_output).is_none());
        assert_eq!(
            passage(&passage_output)["content"],
            "A scanned page transcript."
        );

        let mut text_state = ToolState::new(&app, collection.clone(), false);
        text_state.collection_id = scope(&collection);
        let text_only = read_source(&text_state, &source, None, None).await.unwrap();
        assert!(image_bytes(&text_only).is_none());
        assert_eq!(passage(&text_only)["content"], "A scanned page transcript.");

        let generic = b"\x89PNG\r\n\x1a\ngeneric-bytes";
        let generic_id = add_source(
            &state,
            &collection,
            "generic.bin",
            "application/octet-stream",
            generic,
        )
        .await;
        let generic_output = read_source(&state, &source_ref(&generic_id), None, None)
            .await
            .unwrap();
        assert_eq!(image_bytes(&generic_output), Some(generic.as_slice()));

        for (name, mime, bytes) in [
            (
                "notes.txt",
                "text/plain",
                b"\x89PNG\r\n\x1a\ntext-bytes".as_slice(),
            ),
            (
                "clip.mp3",
                "audio/mpeg",
                b"\x89PNG\r\n\x1a\naudio-bytes".as_slice(),
            ),
        ] {
            let id = add_source(&state, &collection, name, mime, bytes).await;
            state
                .storage
                .read()
                .await
                .commit_extraction(
                    namespace_id,
                    &id,
                    &extraction(&format!("Content registered as {mime}."), Vec::new()),
                )
                .await
                .unwrap();
            let output = read_source(&state, &source_ref(&id), None, None)
                .await
                .unwrap();
            assert!(
                image_bytes(&output).is_none(),
                "{mime} is not an image candidate"
            );
            assert_eq!(
                passage(&output)["content"],
                format!("Content registered as {mime}.")
            );
        }
    }

    #[tokio::test]
    async fn test_read_source_uses_latest_extraction_and_search_hides_stale_revisions() {
        let (_tmp, mut state) = create_state().await;
        let collection = create_collection(&state, "Latest").await;
        let source_id = add_document(
            &state,
            &collection,
            "Latest.pdf",
            "legacy needle",
            vec![13],
            true,
        )
        .await;
        index_document(&state, &collection, &source_id, "Latest.pdf").await;
        state.collection_id = scope(&collection);
        let source = source_ref(&source_id);

        let first = read_source(&state, &source, None, Some(5)).await.unwrap();
        assert_eq!(passage(&first)["content"], "legac");

        let namespace_id = collection.parse::<iroh_docs::NamespaceId>().unwrap();
        state
            .storage
            .read()
            .await
            .commit_extraction(
                namespace_id,
                &source_id,
                &extraction("updated needle", Vec::new()),
            )
            .await
            .unwrap();

        let stale = search(&state, "legacy").await.unwrap();
        assert!(
            stale.hits.is_empty(),
            "an index record from an older revision is hidden"
        );

        let out = read_source(&state, &source, Some(0), None).await.unwrap();
        assert_eq!(passage(&out)["content"], "updated needle");
    }

    #[tokio::test]
    async fn test_read_source_honours_max_chars_and_char_offsets() {
        let (_tmp, mut state) = create_state().await;
        let collection = create_collection(&state, "Unicode").await;
        let content = "日本a語b";
        let source_id = add_document(
            &state,
            &collection,
            "Unicode.pdf",
            content,
            vec![content.len()],
            true,
        )
        .await;
        state.collection_id = scope(&collection);

        let output = read_source(&state, &source_ref(&source_id), Some(2), Some(2))
            .await
            .unwrap();
        let out = passage(&output);

        assert_eq!(out["content"], "a語");
        assert_eq!(out["offset"], 2);
        assert_eq!(out["next_offset"], 4);
        assert_eq!(out["total_length"], 5);
        assert_eq!(out["has_more_before"], true);
        assert_eq!(out["has_more_after"], true);
    }

    #[tokio::test]
    async fn test_read_source_reports_cross_page_range() {
        let (_tmp, mut state) = create_state().await;
        let collection = create_collection(&state, "Paged").await;
        let source_id = add_document(
            &state,
            &collection,
            "Paged.pdf",
            "0123456789",
            vec![4, 8, 10],
            true,
        )
        .await;
        state.collection_id = scope(&collection);

        let output = read_source(&state, &source_ref(&source_id), Some(3), Some(3))
            .await
            .unwrap();
        let out = passage(&output);

        assert_eq!(out["content"], "345");
        assert_eq!(out["source_range"]["start"], 1);
        assert_eq!(out["source_range"]["end"], 2);
    }

    #[tokio::test]
    async fn test_read_source_rejects_invalid_arguments() {
        let (_tmp, mut state) = create_state().await;
        let collection = create_collection(&state, "Invalid").await;
        let source_id =
            add_document(&state, &collection, "Short.pdf", "short", vec![5], true).await;
        state.collection_id = scope(&collection);
        let source = source_ref(&source_id);

        let err = read_source(&state, &source, Some(99), None)
            .await
            .unwrap_err();
        assert_eq!(err.kind(), ToolErrorKind::InvalidArgs);
        assert!(err.to_string().contains("99"));

        let err = read_source(&state, &source, Some(0), Some(0))
            .await
            .unwrap_err();
        assert_eq!(err.kind(), ToolErrorKind::InvalidArgs);

        let err = read_source(&state, &source, Some(0), Some(8001))
            .await
            .unwrap_err();
        assert_eq!(err.kind(), ToolErrorKind::InvalidArgs);

        let err = read_source(&state, "short.pdf", Some(0), None)
            .await
            .unwrap_err();
        assert_eq!(err.kind(), ToolErrorKind::InvalidArgs);
    }

    #[tokio::test]
    async fn test_read_source_empty_extraction() {
        let (_tmp, mut state) = create_state().await;
        let collection = create_collection(&state, "Empty Extraction").await;
        let source_id = add_document(&state, &collection, "Empty.pdf", "", vec![0], true).await;
        state.collection_id = scope(&collection);

        let output = read_source(&state, &source_ref(&source_id), None, None)
            .await
            .unwrap();
        let out = passage(&output);

        assert_eq!(out["content"], "");
        assert_eq!(out["total_length"], 0);
        assert_eq!(out["next_offset"], 0);
        assert_eq!(out["has_more_before"], false);
        assert_eq!(out["has_more_after"], false);
        assert!(out["source_range"].is_null());
    }

    #[tokio::test]
    async fn test_read_source_rejects_source_outside_scope() {
        let (_tmp, mut state) = create_state().await;
        let collection = create_collection(&state, "Owned").await;
        let source_id = add_document(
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

        let err = read_source(&state, &source_ref(&source_id), None, None)
            .await
            .unwrap_err();
        assert_eq!(err.kind(), ToolErrorKind::NotFound);
    }

    #[tokio::test]
    async fn test_deleted_sources_are_hidden_from_search_and_read() {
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
            .delete_root(namespace_id, &deleted_id)
            .await
            .unwrap();

        // The deleted source's index record is still present here; the tools
        // must hide it before reconciliation evicts it.
        let deleted_record = search::document_external_id(&collection, &deleted_id);
        assert!(
            search::get_indexed_document_by_external_id(&state.search, &deleted_record)
                .unwrap()
                .is_some()
        );

        let out = search(&state, "climate").await.unwrap();
        assert_eq!(out.hits.len(), 1);
        assert_eq!(out.hits[0].source, source_ref(&active_id));
        assert!(!out
            .hits
            .iter()
            .any(|hit| hit.source == source_ref(&deleted_id)));

        let err = read_source(&state, &source_ref(&deleted_id), None, None)
            .await
            .unwrap_err();
        assert_eq!(err.kind(), ToolErrorKind::NotFound);

        state
            .storage
            .read()
            .await
            .restore_root(namespace_id, &deleted_id)
            .await
            .unwrap();

        let out = search(&state, "climate").await.unwrap();
        assert_eq!(out.total_hits, 2);
        let sources: Vec<&str> = out.hits.iter().map(|hit| hit.source.as_str()).collect();
        let deleted_source = source_ref(&deleted_id);
        assert!(sources.contains(&deleted_source.as_str()));

        let output = read_source(&state, &source_ref(&deleted_id), None, None)
            .await
            .unwrap();
        assert!(passage(&output)["content"]
            .as_str()
            .unwrap()
            .contains("recorded at sea"));
    }

    #[tokio::test]
    async fn test_linked_source_stays_readable_after_its_root_is_deleted() {
        let (_tmp, mut state) = create_state().await;
        let collection = create_collection(&state, "Linked").await;
        let bytes = b"linked source bytes";
        let namespace_id = collection.parse::<iroh_docs::NamespaceId>().unwrap();
        let source_id =
            add_source(&state, &collection, "Linked.pdf", "application/pdf", bytes).await;
        state
            .storage
            .read()
            .await
            .commit_extraction(
                namespace_id,
                &source_id,
                &extraction("linked source text", Vec::new()),
            )
            .await
            .unwrap();
        {
            let storage = state.storage.read().await;
            assert_eq!(
                storage
                    .register_link(namespace_id, bytes, "application/pdf")
                    .await
                    .unwrap()
                    .to_hex(),
                source_id
            );
        }
        state.collection_id = scope(&collection);
        index_document(&state, &collection, &source_id, "Stale index name").await;
        let active = search(&state, "linked source text").await.unwrap();
        assert_eq!(active.hits.len(), 1);
        assert_eq!(
            active.hits[0].source_name, "Linked.pdf",
            "the source name comes from the active root, not the index row"
        );

        let other = create_collection(&state, "Other").await;
        state.collection_id = scope(&other);
        assert_eq!(
            read_source(&state, &source_ref(&source_id), None, None)
                .await
                .unwrap_err()
                .kind(),
            ToolErrorKind::NotFound,
            "a source cannot be read from a different collection"
        );
        state.collection_id = scope(&collection);

        state
            .storage
            .read()
            .await
            .delete_root(namespace_id, &source_id)
            .await
            .unwrap();

        let listed = ListSources::new(state.clone())
            .call(&mut ToolContext::new(), ListSourcesArgs {})
            .await
            .unwrap();
        assert!(listed.sources.is_empty());

        let stale = search(&state, "linked source text").await.unwrap();
        assert!(
            stale.hits.is_empty(),
            "a deleted root is hidden from search even when its link keeps the source readable"
        );

        let output = read_source(&state, &source_ref(&source_id), None, None)
            .await
            .unwrap();
        assert_eq!(passage(&output)["content"], "linked source text");
    }

    #[tokio::test]
    async fn test_list_sources_rejects_invalid_collection_id() {
        let (_tmp, mut state) = create_state().await;
        state.collection_id = scope("not-a-namespace-id");

        let err = ListSources::new(state)
            .call(&mut ToolContext::new(), ListSourcesArgs {})
            .await
            .unwrap_err();

        assert_eq!(err.kind(), ToolErrorKind::InvalidArgs);
        assert!(err.to_string().contains("not-a-namespace-id"));
    }

    #[tokio::test]
    async fn test_list_sources_with_valid_scope() {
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

        let out = ListSources::new(state)
            .call(&mut ToolContext::new(), ListSourcesArgs {})
            .await
            .unwrap();

        assert_eq!(out.total, 0);
        assert!(out.sources.is_empty());
    }

    #[tokio::test]
    async fn test_list_sources_reports_page_counts_and_its_refs_are_readable() {
        let (_tmp, mut state) = create_state().await;
        let collection = create_collection(&state, "Paged").await;
        let paged_id = add_document(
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
        index_document(&state, &collection, &paged_id, "Paged.pdf").await;
        state.collection_id = scope(&collection);

        let out = ListSources::new(state.clone())
            .call(&mut ToolContext::new(), ListSourcesArgs {})
            .await
            .unwrap();

        assert_eq!(out.total, 2);
        assert_eq!(out.total_pages, Some(3));
        let sources = &out.sources;
        assert_eq!(sources.len(), 2);
        assert_eq!(sources[0].name, "Paged.pdf");
        assert_eq!(sources[0].source, source_ref(&paged_id));
        assert_eq!(sources[0].page_count, Some(3));
        assert_eq!(sources[1].name, "Unknown.pdf");
        assert_eq!(sources[1].page_count, None);

        let output = read_source(&state, &sources[0].source, Some(0), None)
            .await
            .unwrap();
        assert_eq!(passage(&output)["content"], "0123456789");

        let results = search(&state, "0123456789").await.unwrap();
        let hit = &results.hits[0];
        assert_eq!(hit.source, sources[0].source);
        let output = read_source(&state, &hit.source, Some(0), None)
            .await
            .unwrap();
        assert_eq!(passage(&output)["content"], "0123456789");
    }

    #[tokio::test]
    async fn tool_definitions_declare_required_params() {
        let (_tmp, state) = create_state().await;
        assert_eq!(
            Search::new(state.clone()).parameters()["required"],
            serde_json::json!(["query"])
        );

        assert_eq!(
            Read::new(state.clone()).parameters()["required"],
            serde_json::json!(["source"])
        );

        assert_eq!(ListSources::NAME, "list_sources");
    }
}
