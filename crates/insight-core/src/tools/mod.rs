//! Scoped research tools for the Insight agent.
//!
//! Each tool implements rig's [`Tool`] trait with typed
//! arguments and model-facing JSON schemas. Every tool is fixed to the
//! conversation's collection and calls the same operations the desktop reader
//! uses ([`crate::research`]). Tools use short document numbers; results record
//! the exact extraction that supplied each passage or figure.
//!
//! Search, find and text reads return bounded passages with conversation-scoped
//! segment handles. The transcript uses these stored tool outputs to resolve
//! citations.

mod presentation;

pub(crate) use presentation::{ModelTools, ResultData};

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use rig::message::{ImageMediaType, ToolResultContent};
use rig::tool::{Tool, ToolContext, ToolExecutionError, ToolOutput};
use rig_core::tool::args_schema;
use serde::{Deserialize, Serialize};

use crate::pipeline::SearchCoverage;
use crate::research::{Citation, FilePage, Passage, Research, ResearchError, FIND_LIMIT};

use crate::AppState;

/// Maximum number of files [`SearchCollection`] returns.
const SEARCH_LIMIT: usize = 10;
/// Maximum number of files [`BrowseCollection`] shows.
const BROWSE_LIMIT: usize = 25;
/// Bytes read by [`ReadDocument`] when `max_bytes` is omitted.
const DEFAULT_READ_BYTES: usize = 4_000;

/// Per-run state shared by the research tools.
#[derive(Clone)]
pub struct ToolState {
    research: Research,
    /// The conversation's collection: the only collection the tools cover.
    collection_id: String,
    handles: Arc<Mutex<Handles>>,
}

/// Conversation-scoped numbering and image destinations from earlier passages.
#[derive(Default)]
pub struct Handles {
    pub(crate) sources: HashMap<String, usize>,
    pub(crate) paragraphs: HashMap<usize, usize>,
    pub(crate) images: HashMap<String, (Citation, String)>,
}

impl ToolState {
    /// Build collection-scoped tool state with the conversation's source numbers.
    pub fn new(state: &AppState, collection_id: String, handles: Handles) -> Self {
        Self {
            research: Research::for_app(state),
            collection_id,
            handles: Arc::new(Mutex::new(handles)),
        }
    }

    fn source(&self, file_id: &str) -> usize {
        let mut handles = self.handles.lock().unwrap();
        let next = handles.sources.len() + 1;
        *handles.sources.entry(file_id.to_owned()).or_insert(next)
    }

    fn file_id(&self, source: usize) -> Result<String, ToolExecutionError> {
        let handles = self.handles.lock().unwrap();
        handles
            .sources
            .iter()
            .find_map(|(id, &number)| (number == source).then(|| id.clone()))
            .ok_or_else(|| {
                ToolExecutionError::not_found(format!(
                    "Unknown document {source}. Browse or search the collection first."
                ))
            })
    }

    fn prepare_passage(&self, source: usize, mut passage: Passage) -> Passage {
        // Number the entire passage together, even for parallel tool calls.
        let mut handles = self.handles.lock().unwrap();
        for part in &mut passage.segments {
            if !std::mem::take(&mut part.needs_handle) {
                continue;
            }
            let paragraph = handles.paragraphs.entry(source).or_default();
            *paragraph += 1;
            let handle = format!("{source}#{paragraph}");
            if let Some(href) = &part.image {
                handles
                    .images
                    .insert(handle.clone(), (passage.citation.clone(), href.clone()));
            }
            part.handle = Some(handle);
        }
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
        ResearchError::NotFound { .. } => ToolExecutionError::not_found("Document not found"),
        ResearchError::EmptyQuery | ResearchError::InvalidRange { .. } => {
            ToolExecutionError::invalid_args(error.to_string())
        }
        ResearchError::SearchChecking => ToolExecutionError::other("Search is not ready yet"),
        ResearchError::NotExtracted { .. }
        | ResearchError::WaitingForContent { .. }
        | ResearchError::ArtifactNotFound { .. } => {
            ToolExecutionError::other("Cannot read this document")
        }
        ResearchError::Storage(error) => {
            log::error!("Research tool failed: {error:#}");
            ToolExecutionError::other("Could not retrieve the requested evidence")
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
    /// Keywords or a phrase in double quotes. Put the most important keywords first:
    /// the search can drop trailing terms to find more results. Search alternative terms separately.
    pub query: String,
    /// Number of ranked documents to skip. Defaults to 0.
    /// Use the previous result's `next_offset` to continue the same search.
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
    /// Conversation-local document number.
    pub source: usize,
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
            "Search the collection's document text. Returns the number of matching documents and \
             up to {SEARCH_LIMIT} ranked results, each with one citable excerpt. Use `find_in_document` \
             to locate other relevant passages or `read_document` to read more context."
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
                .map(|hit| {
                    let source = self.state.source(&hit.file_id);
                    SearchToolHit {
                        source,
                        partially_indexed: hit.partially_indexed,
                        match_count: hit.match_count,
                        passage: self.state.prepare_passage(source, hit.passage),
                    }
                })
                .collect(),
        })
    }
}

// ==================== find_in_document ====================

/// Keyword search within one indexed file.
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
    /// Document number from a browse or search result in this conversation.
    /// Use `2` for `[2]` or `<source id="2" ...>`.
    pub document: usize,
    /// Keywords or a phrase in double quotes. As in `search_collection`, trailing keywords may be dropped.
    pub query: String,
    /// Number of matches to skip. Defaults to 0.
    /// Use the previous result's `next_offset` to continue the same search.
    pub offset: Option<usize>,
}

/// One page of citable matches within a file.
#[derive(Debug, Serialize, Deserialize)]
pub struct FindOutput {
    /// Conversation-local document number.
    pub source: usize,
    /// Whether only part of this file was indexed.
    pub partially_indexed: bool,
    /// Collection index coverage, even on an empty page.
    pub coverage: SearchCoverage,
    /// Matches in reading order.
    pub passages: Vec<Passage>,
    /// Occurrences to skip, or null at the end.
    pub next_offset: Option<usize>,
}

impl Tool for FindInDocument {
    const NAME: &'static str = "find_in_document";
    type Args = FindArgs;
    type Output = FindOutput;
    type Error = ToolExecutionError;

    fn description(&self) -> String {
        format!(
            "Locate passages within a known document using the same keyword search as `search_collection`. \
             Returns up to {FIND_LIMIT} matches in reading order, each with surrounding text and citation markers."
        )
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
                &self.state.file_id(args.document)?,
                &args.query,
                args.offset.unwrap_or(0),
            )
            .await
            .map_err(research_error)?;
        Ok(FindOutput {
            source: args.document,
            partially_indexed: page.partially_indexed,
            coverage: page.coverage,
            passages: page
                .passages
                .into_iter()
                .map(|passage| self.state.prepare_passage(args.document, passage))
                .collect(),
            next_offset: page.next_offset,
        })
    }
}

// ==================== read_document ====================

/// Read a bounded passage of document text.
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
    /// Document number from a browse or search result in this conversation.
    /// Use `2` for `[2]` or `<source id="2" ...>`.
    pub document: usize,
    /// Starting byte. Omit to read from the beginning. Use a search or find result's
    /// `offset` to start at that passage, or a previous read's `next_offset` to continue.
    pub offset: Option<usize>,
    /// Maximum amount of text to return in bytes. Defaults to 4,000. Maximum 32,768.
    pub max_bytes: Option<usize>,
}

/// A citable window of document text.
#[derive(Debug, Serialize, Deserialize)]
pub struct ReadOutput {
    /// Conversation-local document number.
    pub source: usize,
    /// The text and its location in the extraction.
    pub passage: Passage,
}

impl Tool for ReadDocument {
    const NAME: &'static str = "read_document";
    type Args = ReadArgs;
    type Output = ReadOutput;
    type Error = ToolExecutionError;

    fn description(&self) -> String {
        "Read a continuous passage of a document, including text that did not match a search. \
         Use it to understand the surrounding context, follow an argument or read a document in full. \
         Returns text with citation markers and, if there is more to read, the location to continue from."
            .into()
    }

    fn parameters(&self) -> serde_json::Value {
        args_schema::<ReadArgs>()
    }

    async fn call(
        &self,
        _context: &mut ToolContext,
        args: ReadArgs,
    ) -> Result<ReadOutput, ToolExecutionError> {
        let passage = self
            .state
            .research()
            .read(
                namespace(&self.state)?,
                &self.state.file_id(args.document)?,
                args.offset.unwrap_or(0),
                args.max_bytes.unwrap_or(DEFAULT_READ_BYTES),
            )
            .await
            .map_err(research_error)?;

        Ok(ReadOutput {
            source: args.document,
            passage: self.state.prepare_passage(args.document, passage),
        })
    }
}

// ==================== view_image ====================

/// Inspect an image seen in a passage, for models that accept images.
pub struct ViewImage {
    state: ToolState,
}

impl ViewImage {
    /// Build the tool over one run's state.
    pub fn new(state: ToolState) -> Self {
        Self { state }
    }
}

/// Arguments of [`ViewImage`].
#[derive(Deserialize, schemars::JsonSchema)]
pub struct ViewImageArgs {
    /// Copy the marker immediately preceding `Image`, without brackets.
    /// For example, for `[2#3] Image`, pass `"2#3"`.
    pub image: String,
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

impl Tool for ViewImage {
    const NAME: &'static str = "view_image";
    type Args = ViewImageArgs;
    type Output = ToolOutput;
    type Error = ToolExecutionError;

    fn description(&self) -> String {
        "View an image embedded in a document, such as a chart, photograph or scanned page. \
         Passages identify images with the word `Image` after a citation marker. \
         Use that same marker to cite the image."
            .into()
    }

    fn parameters(&self) -> serde_json::Value {
        args_schema::<ViewImageArgs>()
    }

    async fn call(
        &self,
        _context: &mut ToolContext,
        args: ViewImageArgs,
    ) -> Result<ToolOutput, ToolExecutionError> {
        let namespace = namespace(&self.state)?;
        let handle = args.image;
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

        let media_type = ImageMediaType::sniff(&figure.bytes);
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

// ==================== browse_collection ====================

/// Browse documents in filename order.
pub struct BrowseCollection {
    state: ToolState,
}

impl BrowseCollection {
    /// Build the tool over one run's state.
    pub fn new(state: ToolState) -> Self {
        Self { state }
    }
}

/// Arguments of [`BrowseCollection`].
#[derive(Default, Deserialize, schemars::JsonSchema)]
pub struct BrowseArgs {
    /// Keywords that must all match the filename. Omit to list all documents.
    pub filename: Option<String>,
    /// Number of documents to skip. Defaults to 0.
    /// Use the previous result's `next_offset` to continue with the same filter.
    pub offset: Option<usize>,
}

/// A catalog page with the document numbers issued by this conversation.
#[derive(Debug, Serialize, Deserialize)]
pub struct BrowseOutput {
    /// The collection these documents belong to.
    pub collection_id: String,
    /// Document numbers in filename order, for the names shown to the model.
    pub sources: Vec<usize>,
    /// Files and their metadata for the activity view.
    pub page: FilePage,
}

impl BrowseOutput {
    pub(crate) fn documents(&self) -> impl Iterator<Item = (usize, &str, &str)> {
        self.sources
            .iter()
            .copied()
            .zip(
                self.page
                    .files
                    .iter()
                    .filter_map(|file| Some((file.id.as_str(), file.name.as_deref()?))),
            )
            .map(|(number, (id, name))| (number, id, name))
    }
}

impl Tool for BrowseCollection {
    const NAME: &'static str = "browse_collection";
    type Args = BrowseArgs;
    type Output = BrowseOutput;
    type Error = ToolExecutionError;

    fn description(&self) -> String {
        format!(
            "Explore the collection by filename. Returns the total number of matching documents and \
             up to {BROWSE_LIMIT} filenames in alphabetical order, each with a document number you can \
             use to read or search that document. Does not search document contents."
        )
    }

    fn parameters(&self) -> serde_json::Value {
        args_schema::<BrowseArgs>()
    }

    async fn call(
        &self,
        _context: &mut ToolContext,
        args: BrowseArgs,
    ) -> Result<BrowseOutput, ToolExecutionError> {
        let namespace = namespace(&self.state)?;
        let page = self
            .state
            .research()
            .browse(
                namespace,
                args.filename.as_deref().unwrap_or_default(),
                args.offset.unwrap_or(0),
                BROWSE_LIMIT,
            )
            .await
            .map_err(research_error)?;
        let sources = page
            .files
            .iter()
            .filter(|file| file.name.is_some())
            .map(|file| self.state.source(&file.id))
            .collect();
        Ok(BrowseOutput {
            collection_id: self.state.collection_id.clone(),
            sources,
            page,
        })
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

    fn scope(app: &crate::AppState, namespace: iroh_docs::NamespaceId) -> ToolState {
        ToolState::new(app, namespace.to_string(), Handles::default())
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

    async fn read(state: &ToolState, args: ReadArgs) -> Result<ReadOutput, ToolExecutionError> {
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
        let (namespace, file_id) = import_and_wait(&app, &path, "digital").await;
        let state = scope(&app, namespace);

        let response = search(&state, "digital").await.unwrap();
        let passage = &response.hits[0].passage;
        let handles: Vec<_> = passage
            .segments
            .iter()
            .filter_map(|s| s.handle.clone())
            .collect();
        assert_eq!(handles.first().map(String::as_str), Some("1#1"));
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
                document: response.hits[0].source,
                offset: Some(quote.start_byte),
                max_bytes: Some(32),
            },
        )
        .await
        .unwrap();
        let read = output.passage;
        let expected = format!("1#{}", handles.len() + 1);
        assert_eq!(
            read.segments.iter().find_map(|s| s.handle.as_ref()),
            Some(&expected)
        );
        assert!(read.text().starts_with("digital"));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn view_image_reuses_the_passage_handle() {
        let (temp, app) = app().await;
        let path = temp.path().join("resource.pdf");
        std::fs::write(&path, RESOURCE_PDF).unwrap();
        let (namespace, file_id) = import_and_wait(&app, &path, "Figure evidence").await;

        let state = scope(&app, namespace);
        let response = search(&state, "figure").await.unwrap();
        let passage = &response.hits[0].passage;
        let image = passage.segments.iter().find(|s| s.image.is_some()).unwrap();
        let start = passage.citation.start_byte + passage.text().find(&image.text).unwrap();
        // Drop the opening `!` and cut off the end of the destination.
        let clipped = read(
            &state,
            ReadArgs {
                document: response.hits[0].source,
                offset: Some(start + 1),
                max_bytes: Some(image.text.len() - 3),
            },
        )
        .await
        .unwrap()
        .passage;
        assert_eq!(clipped.text(), image.text[1..image.text.len() - 2]);
        assert_eq!(clipped.citation.end_byte, start + image.text.len() - 2);
        assert!(clipped.has_more_after);
        let view = ViewImage::new(state);
        for image in [image, &clipped.segments[0]] {
            let handle = image.handle.as_ref().unwrap();
            let output = view
                .call(
                    &mut ToolContext::new(),
                    ViewImageArgs {
                        image: handle.clone(),
                    },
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
            assert!(image_bytes(&output)
                .unwrap()
                .starts_with(&[0xff, 0xd8, 0xff]));
        }
    }

    /// A trashed file is not searchable and cannot be read.
    #[tokio::test(flavor = "multi_thread")]
    async fn trashed_file_is_hidden_and_unreadable() {
        let (temp, app) = app().await;
        let path = temp.path().join("text.pdf");
        std::fs::write(&path, TEXT_PDF).unwrap();
        let (namespace, file_id) = import_and_wait(&app, &path, "digital").await;
        let state = scope(&app, namespace);

        let number = search(&state, "digital").await.unwrap().hits[0].source;
        app.pipeline.trash_file(namespace, &file_id).await.unwrap();
        let response = search(&state, "digital").await.unwrap();
        assert!(response.hits.is_empty());
        assert_eq!(response.total_hits, 0);
        let err = read(
            &state,
            ReadArgs {
                document: number,
                offset: None,
                max_bytes: None,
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
        import_and_wait(&app, &path, "digital").await;
        let other = app.storage.create_collection("Other").await.unwrap().0;
        let state = scope(&app, other);

        assert!(search(&state, "digital").await.unwrap().hits.is_empty());
        let err = read(
            &state,
            ReadArgs {
                document: 1,
                offset: None,
                max_bytes: None,
            },
        )
        .await
        .unwrap_err();
        assert_eq!(err.kind(), ToolErrorKind::NotFound);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn browse_collection_reports_status_and_totals() {
        let (temp, app) = app().await;
        let path = temp.path().join("text.pdf");
        std::fs::write(&path, TEXT_PDF).unwrap();
        let (namespace, file_id) = import_and_wait(&app, &path, "digital").await;

        let page = BrowseCollection::new(scope(&app, namespace))
            .call(&mut ToolContext::new(), BrowseArgs::default())
            .await
            .unwrap()
            .page;
        assert_eq!(page.total, 1);
        let [file] = page.files.as_slice() else {
            panic!("expected one listed file: {page:?}");
        };
        assert_eq!(file.id, file_id);
        assert_eq!(file.name.as_deref(), Some("text.pdf"));
        assert!(matches!(file.status, FileStatus::Selected { .. }));
        assert_eq!(file.partially_indexed, Some(false));

        app.pipeline.trash_file(namespace, &file_id).await.unwrap();
        let list = BrowseCollection::new(scope(&app, namespace));
        let page = list
            .call(&mut ToolContext::new(), BrowseArgs::default())
            .await
            .unwrap()
            .page;
        assert!(page.files.is_empty());
        assert_eq!(page.total, 0);
    }

    /// Tool schemas name their required arguments.
    #[tokio::test]
    async fn tool_definitions_declare_required_params() {
        let (temp, app) = app().await;
        let state = ToolState::new(&app, temp.path().display().to_string(), Handles::default());
        assert_eq!(
            SearchCollection::new(state.clone()).parameters()["required"],
            serde_json::json!(["query"])
        );
        assert_eq!(
            FindInDocument::new(state.clone()).parameters()["required"],
            serde_json::json!(["document", "query"])
        );
        assert_eq!(
            ReadDocument::new(state.clone()).parameters()["required"],
            serde_json::json!(["document"])
        );
        assert_eq!(
            ViewImage::new(state.clone()).parameters()["required"],
            serde_json::json!(["image"])
        );
        assert!(BrowseCollection::new(state)
            .parameters()
            .get("required")
            .is_none());
    }

    /// The citation a hit carries is the exact file and revision that the
    /// passage was sliced from.
    #[tokio::test(flavor = "multi_thread")]
    async fn citations_name_the_file_and_revision() {
        let (temp, app) = app().await;
        let path = temp.path().join("text.pdf");
        std::fs::write(&path, TEXT_PDF).unwrap();
        let (namespace, file_id) = import_and_wait(&app, &path, "digital").await;
        let state = scope(&app, namespace);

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
