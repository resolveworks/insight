//! Scoped research tools for the Insight agent.
//!
//! Each tool implements rig's [`Tool`] trait with typed
//! arguments and model-facing JSON schemas. Every tool is fixed to the
//! conversation's collection and calls the same operations the desktop reader
//! uses ([`crate::research`]). Tools address files by ID; results record
//! the exact extraction that supplied each passage or figure.
//!
//! Search, find and text reads return bounded passages with conversation-scoped
//! segment handles. The transcript uses these stored tool outputs to resolve
//! citations.

mod segmentation;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use rig::message::{ImageMediaType, ToolResultContent};
use rig::tool::{Tool, ToolContext, ToolExecutionError, ToolOutput};
use rig_core::tool::args_schema;
use serde::{Deserialize, Serialize};

use crate::pipeline::SearchCoverage;
use crate::research::{
    Citation, EvidenceSegment, FilePage, Passage, Research, ResearchError, FIND_LIMIT,
};

use crate::AppState;

/// Maximum number of files [`SearchCollection`] returns.
const SEARCH_LIMIT: usize = 25;
/// Maximum number of files [`ListFiles`] shows.
const MAX_FILES_TO_SHOW: usize = 25;
/// Bytes read by [`ReadFile`] when `max_bytes` is omitted.
const DEFAULT_READ_BYTES: usize = 4_000;

/// Per-run state shared by the research tools.
#[derive(Clone)]
pub struct ToolState {
    research: Research,
    /// The conversation's collection: the only collection the tools cover.
    collection_id: String,
    /// Whether the run's model can view images.
    native_images: bool,
    handles: Arc<Mutex<Handles>>,
}

/// Conversation-scoped numbering and image destinations from earlier passages.
#[derive(Default)]
pub struct Handles {
    pub(crate) highest: usize,
    pub(crate) images: HashMap<String, (Citation, String)>,
}

impl ToolState {
    /// Build collection-scoped tool state for one model run. Handles start
    /// after the highest evidence number in conversation history (0 if none).
    pub fn new(
        state: &AppState,
        collection_id: String,
        native_images: bool,
        handles: Handles,
    ) -> Self {
        Self {
            research: Research::for_app(state),
            collection_id,
            native_images,
            handles: Arc::new(Mutex::new(handles)),
        }
    }

    fn prepare_passage(&self, mut passage: Passage) -> Passage {
        let text = passage.text();
        let parts = segmentation::segments(&text);
        // Number the entire passage together, even for parallel tool calls.
        let mut handles = self.handles.lock().unwrap();
        passage.segments = parts
            .into_iter()
            .map(|part| {
                let handle = part.citable.then(|| {
                    handles.highest += 1;
                    let handle = format!("e{}", handles.highest);
                    if let Some(href) = &part.image {
                        handles
                            .images
                            .insert(handle.clone(), (passage.citation.clone(), href.clone()));
                    }
                    handle
                });
                EvidenceSegment {
                    handle,
                    text: part.text.to_owned(),
                    image: part.image,
                }
            })
            .collect();
        passage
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
        ResearchError::EmptyFindQuery | ResearchError::InvalidRange { .. } => {
            ToolExecutionError::invalid_args(error.to_string())
        }
        ResearchError::SearchChecking
        | ResearchError::NotExtracted { .. }
        | ResearchError::WaitingForContent { .. }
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
    /// Number of ranked files to skip (default 0). For another page,
    /// use `next_offset` from a search with the same query.
    pub offset: Option<usize>,
}

/// The search tool's ranked results with addressable evidence segments.
#[derive(Debug, Serialize, Deserialize)]
pub struct SearchOutput {
    /// Count in the index snapshot, before the tool's limit.
    pub total_hits: usize,
    /// Offset for the next page of files, or null at the end.
    pub next_offset: Option<usize>,
    /// The returned files in rank order.
    pub hits: Vec<SearchToolHit>,
    /// Search completeness, even when no matches are returned.
    pub coverage: SearchCoverage,
}

/// One ranked file with a citable preview.
#[derive(Debug, Serialize, Deserialize)]
pub struct SearchToolHit {
    /// The file's relevance score.
    pub score: f64,
    /// Whether only part of the text is indexed for discovery.
    pub partially_indexed: bool,
    /// Individual body hits, not a count of literal occurrences of the query.
    pub match_count: usize,
    /// A single citable preview of this file.
    pub passage: Passage,
}

impl Tool for SearchCollection {
    const NAME: &'static str = "search_collection";
    type Args = SearchArgs;
    type Output = SearchOutput;
    type Error = ToolExecutionError;

    fn description(&self) -> String {
        format!(
            "Discover files by keyword in their text and filenames. Returns up to {SEARCH_LIMIT} ranked files with one citable preview each (the opening for filename-only hits). `match_count` counts individual keyword matches, not exact phrases. For more files, pass a non-null `next_offset` as `offset`. Check `coverage` even on empty pages. Use the preview citation's `file_id` with `find_in_file` for more keyword matches or `read_file` for more context."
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
                    passage: self.state.prepare_passage(hit.passage),
                })
                .collect(),
        })
    }
}

// ==================== find_in_file ====================

/// Keyword search within one indexed file.
pub struct FindInFile {
    state: ToolState,
}

impl FindInFile {
    /// Build the tool over one run's state.
    pub fn new(state: ToolState) -> Self {
        Self { state }
    }
}

/// Arguments of [`FindInFile`].
#[derive(Deserialize, schemars::JsonSchema)]
pub struct FindArgs {
    /// File ID from a search, listing or citation.
    pub file: String,
    /// Keywords or a double-quoted phrase, as in `search_collection`.
    pub query: String,
    /// Occurrences to skip (default 0); use the previous page's `next_offset`.
    pub offset: Option<usize>,
}

/// One page of citable matches within a file.
#[derive(Debug, Serialize, Deserialize)]
pub struct FindOutput {
    /// Whether only part of this file was indexed.
    pub partially_indexed: bool,
    /// Collection index coverage, even on an empty page.
    pub coverage: SearchCoverage,
    /// Matches in reading order.
    pub passages: Vec<Passage>,
    /// Occurrences to skip, or null at the end.
    pub next_offset: Option<usize>,
}

impl Tool for FindInFile {
    const NAME: &'static str = "find_in_file";
    type Args = FindArgs;
    type Output = FindOutput;
    type Error = ToolExecutionError;

    fn description(&self) -> String {
        format!("Find body matches within one indexed file using the same keywords, prefixes, typo tolerance and quoted phrases as `search_collection`. Returns up to {FIND_LIMIT} matches in reading order with citable context. Check `coverage` and `partially_indexed` even on empty pages. For more matches, pass a non-null `next_offset` as `offset`. To read further, use `read_file` with the citation's start_byte, not this tool's offset.")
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
                &args.file,
                &args.query,
                args.offset.unwrap_or(0),
            )
            .await
            .map_err(research_error)?;
        Ok(FindOutput {
            partially_indexed: page.partially_indexed,
            coverage: page.coverage,
            passages: page
                .passages
                .into_iter()
                .map(|passage| self.state.prepare_passage(passage))
                .collect(),
            next_offset: page.next_offset,
        })
    }
}

// ==================== read_file ====================

/// Read a bounded passage, or a figure, of one file.
pub struct ReadFile {
    state: ToolState,
}

impl ReadFile {
    /// Build the tool over one run's state.
    pub fn new(state: ToolState) -> Self {
        Self { state }
    }
}

/// Arguments of [`ReadFile`].
#[derive(Deserialize, schemars::JsonSchema)]
pub struct ReadArgs {
    /// File ID to read text from. Omit when opening an image.
    pub file: Option<String>,
    /// UTF-8 byte offset to start reading at (default 0). Use a passage's
    /// `citation.start_byte`.
    pub offset: Option<usize>,
    /// Maximum bytes to return (default 4000, maximum 32768).
    pub max_bytes: Option<usize>,
    /// To view an image, pass its segment handle, e.g. "e42".
    pub figure: Option<String>,
}

/// The exact retained figure addressed by a successful tool read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FigureReference {
    /// Collection in which the source was read.
    pub collection_id: String,
    /// Hash of the original source bytes.
    pub file_id: String,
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
    /// The same handle as in the original passage.
    pub handle: String,
    /// What the model can know about the image returned alongside this result.
    pub description: String,
}

/// The structured source data in a successful `read_file` result.
#[derive(Deserialize)]
#[serde(untagged)]
pub(crate) enum ReadEvidence {
    Passage(Passage),
    Figure(ReadFigure),
}

impl Tool for ReadFile {
    const NAME: &'static str = "read_file";
    type Args = ReadArgs;
    type Output = ToolOutput;
    type Error = ToolExecutionError;

    fn description(&self) -> String {
        r#"Read text with {"file":"file_id"} or inspect an image with its segment handle, e.g. {"figure":"e42"}."#.into()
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

        if let Some(handle) = args.figure {
            return self.open_figure(namespace, handle).await;
        }
        let file = args.file.ok_or_else(|| {
            ToolExecutionError::invalid_args("Provide a file ID or an image handle")
        })?;

        let passage = self
            .state
            .research()
            .read(
                namespace,
                &file,
                args.offset.unwrap_or(0),
                args.max_bytes.unwrap_or(DEFAULT_READ_BYTES),
            )
            .await
            .map_err(research_error)?;

        let output = self.state.prepare_passage(passage);
        let value = serde_json::to_value(output).map_err(ToolExecutionError::from_error)?;
        Ok(ToolOutput::json(value))
    }
}

impl ReadFile {
    /// Open one figure, as an image for a vision-capable model and as an
    /// honest description otherwise.
    async fn open_figure(
        &self,
        namespace: iroh_docs::NamespaceId,
        handle: String,
    ) -> Result<ToolOutput, ToolExecutionError> {
        let (source, href) = self
            .state
            .handles
            .lock()
            .unwrap()
            .images
            .get(&handle)
            .cloned()
            .ok_or_else(|| {
                ToolExecutionError::invalid_args(format!("{handle} is not an image handle"))
            })?;
        let (occurrence, figure) = self
            .state
            .research()
            .passage_figure(namespace, &source.file_id, &source.revision, &href)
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
                file_id: source.file_id,
                revision: source.revision,
                occurrence,
            },
            handle,
            description: note.into(),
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

// ==================== list_files ====================

/// List the conversation's collection files.
pub struct ListFiles {
    state: ToolState,
}

impl ListFiles {
    /// Build the tool over one run's state.
    pub fn new(state: ToolState) -> Self {
        Self { state }
    }
}

/// Arguments of [`ListFiles`].
#[derive(Deserialize, schemars::JsonSchema)]
pub struct ListFilesArgs {}

impl Tool for ListFiles {
    const NAME: &'static str = "list_files";
    type Args = ListFilesArgs;
    type Output = FilePage;
    type Error = ToolExecutionError;

    fn description(&self) -> String {
        format!(
            "List up to {MAX_FILES_TO_SHOW} visible files by name with their extraction status. `total` counts visible files in the local catalog, which can lag during indexing or sync; check `coverage`. Use `search_collection` to find indexed evidence beyond this preview."
        )
    }

    fn parameters(&self) -> serde_json::Value {
        args_schema::<ListFilesArgs>()
    }

    async fn call(
        &self,
        _context: &mut ToolContext,
        _args: ListFilesArgs,
    ) -> Result<FilePage, ToolExecutionError> {
        let namespace = namespace(&self.state)?;
        let page = self
            .state
            .research()
            .files(namespace, MAX_FILES_TO_SHOW)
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
    use crate::research::{Citation, FileStatus};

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
    /// file is searchable.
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
        let file_id = tokio::time::timeout(std::time::Duration::from_secs(120), async {
            loop {
                let result = research.search(namespace, query, 0, 10).await.unwrap();
                if let Some(hit) = result.hits.into_iter().next() {
                    break hit.file_id;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the imported file never became searchable");

        (namespace, file_id)
    }

    fn scope(app: &crate::AppState, namespace: iroh_docs::NamespaceId, images: bool) -> ToolState {
        ToolState::new(app, namespace.to_string(), images, Handles::default())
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
        ReadFile::new(state.clone())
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

    /// A search hit's citation resolves to the same text through `read_file`.
    #[tokio::test(flavor = "multi_thread")]
    async fn search_hit_citation_reads_the_same_text() {
        let (temp, app) = app().await;
        let path = temp.path().join("text.pdf");
        std::fs::write(&path, TEXT_PDF).unwrap();
        let (namespace, file_id) = import_and_wait(&app, &path, "digital").await;
        let state = scope(&app, namespace, false);

        let response = search(&state, "digital").await.unwrap();
        let passage = &response.hits[0].passage;
        let handles: Vec<_> = passage
            .segments
            .iter()
            .filter_map(|s| s.handle.clone())
            .collect();
        assert_eq!(handles.first().map(String::as_str), Some("e1"));
        let (quote, text) = passage.quote().expect("a body match has a quote");
        assert_eq!(quote.file_id, file_id);
        assert_eq!(text, "digital");
        assert_eq!(
            quote.start_byte,
            passage.citation.start_byte + passage.text().find("digital").unwrap()
        );

        let output = read(
            &state,
            ReadArgs {
                file: Some(quote.file_id),
                offset: Some(quote.start_byte),
                max_bytes: Some(32),
                figure: None,
            },
        )
        .await
        .unwrap();
        let read: Passage = serde_json::from_value(output.as_json().unwrap().clone()).unwrap();
        let expected = format!("e{}", handles.len() + 1);
        assert_eq!(
            read.segments.iter().find_map(|s| s.handle.as_ref()),
            Some(&expected)
        );
        assert!(read.text().starts_with("digital"));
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
        let hit = &response.hits[0];
        assert_eq!(hit.match_count, 0);
        assert!(hit.passage.quote().is_none());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn image_reads_reuse_the_passage_handle_with_or_without_vision() {
        let (temp, app) = app().await;
        let path = temp.path().join("resource.pdf");
        std::fs::write(&path, RESOURCE_PDF).unwrap();
        let (namespace, file_id) = import_and_wait(&app, &path, "Figure evidence").await;

        for vision in [false, true] {
            let state = scope(&app, namespace, vision);
            let response = search(&state, "figure").await.unwrap();
            let passage = &response.hits[0].passage;
            let image = passage.segments.iter().find(|s| s.image.is_some()).unwrap();
            let handle = image.handle.as_ref().unwrap();
            let output = read(
                &state,
                serde_json::from_value(serde_json::json!({"figure": handle})).unwrap(),
            )
            .await
            .unwrap();
            let ToolResultContent::Json { value } = &output.as_content()[0] else {
                panic!("expected figure metadata")
            };
            let reference: ReadFigure = serde_json::from_value(value.clone()).unwrap();
            assert_eq!(reference.handle, *handle);
            assert_eq!(reference.figure.file_id, file_id);
            assert_eq!(reference.figure.revision, passage.citation.revision);
            assert_eq!(reference.figure.occurrence, 0);
            if vision {
                assert!(image_bytes(&output)
                    .unwrap()
                    .starts_with(&[0xff, 0xd8, 0xff]));
            } else {
                assert!(image_bytes(&output).is_none());
                assert!(reference.description.contains("No image can be shown"));
            }
            let next = search(&state, "figure").await.unwrap();
            let first = next.hits[0]
                .passage
                .segments
                .iter()
                .find_map(|s| s.handle.as_ref())
                .unwrap();
            let count = passage
                .segments
                .iter()
                .filter(|s| s.handle.is_some())
                .count();
            assert_eq!(first, &format!("e{}", count + 1));
        }
    }

    /// A trashed file is not searchable and cannot be read.
    #[tokio::test(flavor = "multi_thread")]
    async fn trashed_file_is_hidden_and_unreadable() {
        let (temp, app) = app().await;
        let path = temp.path().join("text.pdf");
        std::fs::write(&path, TEXT_PDF).unwrap();
        let (namespace, file_id) = import_and_wait(&app, &path, "digital").await;
        let state = scope(&app, namespace, false);

        app.pipeline.trash_file(namespace, &file_id).await.unwrap();
        let response = search(&state, "digital").await.unwrap();
        assert!(response.hits.is_empty());
        assert_eq!(response.total_hits, 0);
        let err = read(
            &state,
            ReadArgs {
                file: Some(file_id),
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
    /// file does not exist for these tools.
    #[tokio::test(flavor = "multi_thread")]
    async fn files_outside_the_scope_are_not_found() {
        let (temp, app) = app().await;
        let path = temp.path().join("text.pdf");
        std::fs::write(&path, TEXT_PDF).unwrap();
        let (_, file_id) = import_and_wait(&app, &path, "digital").await;
        let other = app.storage.create_collection("Other").await.unwrap().0;
        let state = scope(&app, other, false);

        assert!(search(&state, "digital").await.unwrap().hits.is_empty());
        let err = read(
            &state,
            ReadArgs {
                file: Some(file_id),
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
    async fn list_files_reports_status_and_totals() {
        let (temp, app) = app().await;
        let path = temp.path().join("text.pdf");
        std::fs::write(&path, TEXT_PDF).unwrap();
        let (namespace, file_id) = import_and_wait(&app, &path, "digital").await;

        let page = ListFiles::new(scope(&app, namespace, false))
            .call(&mut ToolContext::new(), ListFilesArgs {})
            .await
            .unwrap();
        assert_eq!(page.total, 1);
        let [file] = page.files.as_slice() else {
            panic!("expected one listed file: {page:?}");
        };
        assert_eq!(file.id, file_id);
        assert_eq!(file.name.as_deref(), Some("text.pdf"));
        assert!(matches!(file.status, FileStatus::Selected { .. }));
        assert_eq!(file.partially_indexed, Some(false));

        app.pipeline.trash_file(namespace, &file_id).await.unwrap();
        let list = ListFiles::new(scope(&app, namespace, false));
        let page = list
            .call(&mut ToolContext::new(), ListFilesArgs {})
            .await
            .unwrap();
        assert!(page.files.is_empty());
        assert_eq!(page.total, 0);
    }

    /// Tool schemas name their required arguments.
    #[tokio::test]
    async fn tool_definitions_declare_required_params() {
        let (temp, app) = app().await;
        let state = ToolState::new(
            &app,
            temp.path().display().to_string(),
            false,
            Handles::default(),
        );
        assert_eq!(
            SearchCollection::new(state.clone()).parameters()["required"],
            serde_json::json!(["query"])
        );
        let read = ReadFile::new(state).parameters();
        assert!(read.get("required").is_none(), "an image needs no file ID");
        assert!(read["properties"].get("figure").is_some());
        assert_eq!(ListFiles::NAME, "list_files");
    }

    /// The citation a hit carries is the exact file and revision that the
    /// passage was sliced from.
    #[tokio::test(flavor = "multi_thread")]
    async fn citations_name_the_file_and_revision() {
        let (temp, app) = app().await;
        let path = temp.path().join("text.pdf");
        std::fs::write(&path, TEXT_PDF).unwrap();
        let (namespace, file_id) = import_and_wait(&app, &path, "digital").await;
        let state = scope(&app, namespace, false);

        let response = search(&state, "digital").await.unwrap();
        let Citation {
            collection_id,
            file_id: cited,
            revision,
            ..
        } = response.hits[0].passage.citation.clone();
        assert_eq!(collection_id, namespace.to_string());
        assert_eq!(cited, file_id);
        assert_eq!(
            revision,
            state
                .research()
                .read(namespace, &file_id, 0, 1)
                .await
                .unwrap()
                .citation
                .revision
        );
    }
}
