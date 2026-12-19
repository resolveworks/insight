//! Scoped research tools and the desktop file reader.
//!
//! Discovery uses the active files and selected revisions in milli.
//! Direct reads resolve current evidence in iroh. The desktop reader can also
//! open retained extractions by root, regardless of selection or trash.
//! All offsets are UTF-8 bytes of the Markdown of one immutable root.

use std::ops::Range;
use std::sync::Arc;

use iroh_blobs::{api::blobs::BlobReader, Hash};
use iroh_docs::NamespaceId;
use serde::{Deserialize, Serialize};

use crate::extraction::Diagnostics;
use crate::pipeline::{Pipeline, SearchCoverage, SearchState};
use crate::search::{self, SearchParams};
use crate::storage::{Evidence, FileHead, FileRecord, Membership, ResourceRef, Selection, Storage};
use crate::AppState;

/// The collection, file, revision and byte range one passage came from.
///
/// The revision is the immutable artifact root that holds the evidence text,
/// so a citation is only ever resolved against the exact bytes it was taken
/// from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Citation {
    /// The collection the file belongs to.
    pub collection_id: String,
    /// The file's original hash.
    pub file_id: String,
    /// The file's filename at the time it was read.
    pub file_name: String,
    /// The artifact root the evidence was read from.
    pub revision: String,
    /// Start byte of the cited text (inclusive).
    pub start_byte: usize,
    /// End byte of the cited text (exclusive).
    pub end_byte: usize,
}

/// A verbatim slice of the passage. Research tools assign handles to citable slices.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvidenceSegment {
    /// Conversation-local reference, absent for spacing and Markdown structure.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    /// Local destination of a Markdown image, resolved within this revision.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    /// Original Markdown, including whitespace.
    pub text: String,
}

/// A figure in a retained extraction, shared by the reader and the read tool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FigureHandle {
    /// Zero-based index among figures in this revision, used for reads and citations.
    pub occurrence: usize,
    /// Exact image destination in the canonical Markdown.
    pub href: String,
    /// The figure's media type.
    pub mime: String,
}

/// A bounded passage of one file, with everything needed to show it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Passage {
    /// Where exactly this passage came from.
    pub citation: Citation,
    /// Consecutive slices whose concatenation is the original passage.
    pub segments: Vec<EvidenceSegment>,
    /// Passage-relative keyword match, independent of citation boundaries.
    pub highlight: Option<Range<usize>>,
    /// Total evidence text length in bytes.
    pub total_bytes: usize,
    /// Whether text exists before the passage.
    pub has_more_before: bool,
    /// Whether text exists after the passage.
    pub has_more_after: bool,
}

impl Passage {
    /// The exact location and text of this passage's highlighted search match.
    pub fn quote(&self) -> Option<(Citation, String)> {
        let range = self.highlight.clone()?;
        let citation = Citation {
            start_byte: self.citation.start_byte + range.start,
            end_byte: self.citation.start_byte + range.end,
            ..self.citation.clone()
        };
        Some((citation, self.text()[range].to_owned()))
    }

    /// The whole passage text.
    pub fn text(&self) -> String {
        self.segments
            .iter()
            .map(|segment| segment.text.as_str())
            .collect()
    }
}

/// A figure's bytes with its media type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FigurePayload {
    /// The figure's media type.
    pub mime: String,
    /// The encoded image bytes.
    pub bytes: Vec<u8>,
}

/// Whether a file is an active member, for display.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum MembershipView {
    /// Visible to listings, search and research tools.
    Active,
    /// Hidden until restored.
    Trashed {
        /// Author that trashed it.
        by: String,
        /// RFC 3339 time it was trashed.
        at: String,
    },
}

impl From<&Membership> for MembershipView {
    fn from(membership: &Membership) -> Self {
        match membership {
            Membership::Active => Self::Active,
            Membership::Trashed { by, at } => Self::Trashed {
                by: by.to_string(),
                at: at.clone(),
            },
        }
    }
}

/// File membership and import metadata for the desktop reader.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileMetadata {
    /// The basename the original was imported under.
    pub name: String,
    /// Whether the file is active or trashed.
    pub membership: MembershipView,
    /// Author that imported the original.
    pub imported_by: String,
    /// RFC 3339 import timestamp.
    pub imported_at: String,
}

impl From<FileRecord> for FileMetadata {
    fn from(record: FileRecord) -> Self {
        Self {
            name: record.name,
            membership: MembershipView::from(&record.membership),
            imported_by: record.imported_by.to_string(),
            imported_at: record.imported_at,
        }
    }
}

/// What the catalog knows about a file’s selection, not its readability.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum FileStatus {
    /// The membership or selection record has not arrived yet.
    WaitingForContent,
    /// The selected revision is known. Only a read establishes availability.
    Selected {
        /// The MIME type the extractor detected for the original.
        mime: String,
    },
}

/// One file as a listing reports it.
///
/// `name` and `membership` are `None` while the membership record's content is
/// still arriving; a file is never shown with a false blank name or a
/// fabricated state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileSummary {
    /// The file's original hash.
    pub id: String,
    /// The basename the original was imported under.
    pub name: Option<String>,
    /// Whether the file is an active member.
    pub membership: Option<MembershipView>,
    /// Author that imported the original.
    pub imported_by: Option<String>,
    /// RFC 3339 import timestamp.
    pub imported_at: Option<String>,
    /// What is known about the file's extraction.
    pub status: FileStatus,
    /// Whether the file is indexed with only partial search coverage.
    /// `None` when the selected extraction is not searchable.
    pub partially_indexed: Option<bool>,
}

impl FileSummary {
    /// Whether this file is an active member.
    pub fn is_active(&self) -> bool {
        matches!(self.membership, Some(MembershipView::Active))
    }
}

/// A page of matching documents in the local catalog.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilePage {
    /// Matching documents in the catalog snapshot, before pagination.
    pub total: usize,
    /// Number of documents to skip for the next page, if any.
    pub next_offset: Option<usize>,
    /// Visible files from the catalog snapshot.
    pub files: Vec<FileSummary>,
    /// Completeness of the local search projection used by this page.
    pub coverage: SearchCoverage,
}

/// A file's complete canonical extraction for the desktop reader.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileExtraction {
    /// The file this extraction describes.
    pub file_id: String,
    /// The file's membership and import metadata.
    pub file: FileMetadata,
    /// The exact root of the Markdown returned here.
    pub revision: String,
    /// The selected extraction's root, if its selection is readable.
    pub current_revision: Option<String>,
    /// When this exact extraction run completed.
    pub created_at: String,
    /// The verbatim canonical Markdown.
    pub markdown: String,
    /// Figures in reading order, one per occurrence.
    pub figures: Vec<FigureHandle>,
    /// How the text was produced and what could not be read.
    pub diagnostics: Diagnostics,
}

/// A half-open UTF-8 byte range in the named extraction's canonical Markdown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct ExtractionRange {
    /// Inclusive start byte.
    pub start_byte: usize,
    /// Exclusive end byte.
    pub end_byte: usize,
}

/// The stored original, ready to stream without buffering the file.
pub struct FileOriginal {
    /// The imported basename.
    pub name: String,
    /// Size in bytes.
    pub len: u64,
    /// The original's bytes.
    pub reader: BlobReader,
}

/// One ranked search hit.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchHit {
    /// The file's original hash.
    pub file_id: String,
    /// The filename.
    pub file_name: String,
    /// The evidence revision the offsets belong to.
    pub revision: String,
    /// Relevance score.
    pub score: f64,
    /// Whether part of the file is outside the search index's coverage.
    pub partially_indexed: bool,
    /// Number of keyword matches in the body, including partial matches.
    pub match_count: usize,
    /// Best matching passage in the document text.
    pub passage: Passage,
}

/// A ranked search over one collection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchResponse {
    /// Count in the index snapshot, before the limit.
    pub total_hits: usize,
    /// Next ranked file offset, if any.
    pub next_offset: Option<usize>,
    /// The returned files in rank order.
    pub hits: Vec<SearchHit>,
    /// Completeness of the local search projection used by this query.
    pub coverage: SearchCoverage,
}

/// A page of keyword matches in one indexed extraction, in reading order.
pub struct FindPage {
    /// Whether milli covers only the beginning of this extraction.
    pub partially_indexed: bool,
    /// Completeness of this collection's index.
    pub coverage: SearchCoverage,
    /// One passage for each occurrence on this page.
    pub passages: Vec<Passage>,
    /// Number of occurrences to skip on the next page, if any.
    pub next_offset: Option<usize>,
}

/// Why a scoped read could not be served.
#[derive(Debug, thiserror::Error)]
pub enum ResearchError {
    /// Search cannot use the index until initial verification finishes.
    #[error("the local search index is still being checked; results are not available yet")]
    SearchChecking,

    /// The file is not an active member of the collection.
    #[error("file {file_id} is not in this collection")]
    NotFound {
        /// The file that was asked for.
        file_id: String,
    },

    /// The file has no readable extraction.
    #[error("file {file_id} has no readable extraction: {message}")]
    NotExtracted {
        /// The file that was asked for.
        file_id: String,
        /// What the collection records instead.
        message: String,
    },

    /// The file's evidence bytes have not been downloaded yet.
    #[error("file {file_id}'s content has not been downloaded yet")]
    WaitingForContent {
        /// The file that was asked for.
        file_id: String,
    },

    /// No retained extraction is cataloged at this collection, source and root.
    #[error("revision {revision} of file {file_id} is not retained in this collection")]
    ArtifactNotFound {
        /// The file whose extraction was requested.
        file_id: String,
        /// The exact root the caller named.
        revision: String,
    },

    /// A blank query cannot locate a body match.
    #[error("query must not be blank")]
    EmptyQuery,

    /// The requested byte range cannot be sliced out of the evidence.
    #[error("{message}")]
    InvalidRange {
        /// What is wrong with the range.
        message: String,
    },

    /// A storage read failed.
    #[error(transparent)]
    Storage(#[from] anyhow::Error),
}

/// The scoped operations over storage and its search projection.
#[derive(Clone)]
pub struct Research {
    /// The local search index.
    index: Arc<milli::Index>,
    pipeline: Arc<Pipeline>,
    /// The collection storage.
    storage: Arc<Storage>,
}

/// Largest window a single read returns.
pub const MAX_PASSAGE_BYTES: usize = 32 * 1024;

/// Maximum occurrences in one find response.
pub const FIND_LIMIT: usize = 10;

/// Largest number of ranked hits one search returns.
pub const MAX_SEARCH_HITS: usize = 50;

impl Research {
    /// Use the application's live coverage and reconciliation pipeline.
    pub(crate) fn for_app(state: &AppState) -> Self {
        Self {
            index: state.search_index.reader().clone(),
            pipeline: state.pipeline.clone(),
            storage: state.storage.clone(),
        }
    }

    // Opening a milli snapshot and sampling pipeline progress are separate
    // operations. Even a zero-hit query must notice a concurrent index commit.
    async fn search_snapshot(&self, collection_id: &str) -> (SearchCoverage, u64) {
        self.pipeline
            .get_progress(collection_id)
            .await
            .map(|p| (p.search, p.listing_revision))
            .unwrap_or_default()
    }

    fn index_for(&self, status: SearchState) -> Result<&milli::Index, ResearchError> {
        if status == SearchState::Checking {
            Err(ResearchError::SearchChecking)
        } else {
            Ok(&self.index)
        }
    }

    // =====================================================================
    // Indexed discovery
    // =====================================================================

    /// Browse active documents in filename order, including those awaiting content.
    pub async fn browse(
        &self,
        collection: NamespaceId,
        filename: &str,
        offset: usize,
        limit: usize,
    ) -> Result<FilePage, ResearchError> {
        let collection_id = collection.to_string();
        let snapshot = self.search_snapshot(&collection_id).await;
        let index = self.index_for(snapshot.0.catalog)?;
        let catalog =
            search::catalog_window(index, &collection_id, false, filename, offset, limit, None)?;
        // The desktop viewport clamps to the last row. A page beyond the end is empty.
        let files = if offset < catalog.total {
            catalog.files
        } else {
            Vec::new()
        };
        let end = offset + files.len();
        Ok(FilePage {
            total: catalog.total,
            next_offset: (!files.is_empty() && end < catalog.total).then_some(end),
            files,
            coverage: self.coverage_after(&collection_id, snapshot).await,
        })
    }

    /// Ranked search over one index snapshot. Offsets and totals count files.
    pub async fn search(
        &self,
        collection: NamespaceId,
        query: &str,
        offset: usize,
        limit: usize,
    ) -> Result<SearchResponse, ResearchError> {
        if query.trim().is_empty() {
            return Err(ResearchError::EmptyQuery);
        }
        let collection_id = collection.to_string();
        let snapshot = self.search_snapshot(&collection_id).await;
        let results = search::search_index(
            self.index_for(snapshot.0.evidence)?,
            SearchParams {
                query,
                limit: limit.min(MAX_SEARCH_HITS),
                offset,
                collection_id: &collection_id,
            },
        )?;
        let end = offset + results.hits.len();
        Ok(SearchResponse {
            total_hits: results.total_hits,
            next_offset: (!results.hits.is_empty() && end < results.total_hits).then_some(end),
            hits: results.hits,
            coverage: self.coverage_after(&collection_id, snapshot).await,
        })
    }

    /// Page through milli's body matches for one indexed file.
    pub async fn find(
        &self,
        collection: NamespaceId,
        file_id: &str,
        query: &str,
        offset: usize,
    ) -> Result<FindPage, ResearchError> {
        if query.trim().is_empty() {
            return Err(ResearchError::EmptyQuery);
        }
        let collection_id = collection.to_string();
        let snapshot = self.search_snapshot(&collection_id).await;
        let page = search::find_in_file(
            self.index_for(snapshot.0.evidence)?,
            &collection_id,
            file_id,
            query,
            offset,
        )?
        .ok_or_else(|| ResearchError::NotFound {
            file_id: file_id.to_owned(),
        })?;
        Ok(FindPage {
            passages: page.passages,
            partially_indexed: page.partially_indexed,
            next_offset: page.next_offset,
            coverage: self.coverage_after(&collection_id, snapshot).await,
        })
    }

    /// A page is consistent within milli, but may predate a concurrent commit.
    async fn coverage_after(
        &self,
        collection_id: &str,
        snapshot: (SearchCoverage, u64),
    ) -> SearchCoverage {
        let mut coverage = snapshot.0;
        if snapshot != self.search_snapshot(collection_id).await {
            mark_incomplete(&mut coverage.catalog);
            mark_incomplete(&mut coverage.evidence);
        }
        coverage
    }

    /// Read a bounded window of a file's current evidence.
    pub async fn read(
        &self,
        collection: NamespaceId,
        file_id: &str,
        start_byte: usize,
        max_bytes: usize,
    ) -> Result<Passage, ResearchError> {
        let (record, revision, evidence) = self.ready_file(collection, file_id).await?;

        let max_bytes = max_bytes.clamp(1, MAX_PASSAGE_BYTES);
        let end = evidence
            .text
            .floor_char_boundary(start_byte.saturating_add(max_bytes));

        window(
            &evidence.text,
            &record.name,
            &collection.to_string(),
            file_id,
            &revision,
            start_byte..end,
            None,
        )
    }

    // =====================================================================
    // Desktop reader
    // =====================================================================

    /// One active or trashed file's metadata, without its selection or evidence.
    pub async fn file(
        &self,
        collection: NamespaceId,
        file_id: &str,
    ) -> Result<FileMetadata, ResearchError> {
        let (record, _) = self.reader_record(collection, file_id, None).await?;
        Ok(record.into())
    }

    /// The full extraction, either current and active or explicitly named.
    /// Ranges are checked against the exact named Markdown, without a passage
    /// limit, and never applied to the current extraction implicitly.
    pub async fn extraction(
        &self,
        collection: NamespaceId,
        file_id: &str,
        revision: Option<&str>,
        ranges: &[ExtractionRange],
    ) -> Result<FileExtraction, ResearchError> {
        if revision.is_none() && !ranges.is_empty() {
            return Err(ResearchError::InvalidRange {
                message: "citation ranges require an explicit extraction revision".to_string(),
            });
        }
        let (record, root, current_revision) = if let Some(revision) = revision {
            let (record, root) = self
                .reader_record(collection, file_id, Some(revision))
                .await?;
            let current = self.storage.selected_revision(collection, file_id).await?;
            (record, root.expect("named extraction"), current)
        } else {
            let (record, root) = self.main_extraction(collection, file_id).await?;
            (record, root, Some(root.to_hex()))
        };
        let evidence = self
            .storage
            .artifact_evidence(collection, file_id, root)
            .await?
            .ok_or_else(|| waiting(file_id))?;
        for range in ranges {
            if range.start_byte >= range.end_byte
                || evidence
                    .text
                    .get(range.start_byte..range.end_byte)
                    .is_none()
            {
                return Err(ResearchError::InvalidRange {
                    message: format!(
                        "bytes {}..{} are not a nonempty UTF-8 range of the {}-byte extraction",
                        range.start_byte,
                        range.end_byte,
                        evidence.text.len()
                    ),
                });
            }
        }
        Ok(FileExtraction {
            file_id: file_id.to_owned(),
            file: record.into(),
            revision: root.to_hex(),
            current_revision,
            created_at: evidence.created_at,
            markdown: evidence.text,
            figures: figure_handles(&evidence.resources),
            diagnostics: evidence.diagnostics,
        })
    }

    /// A desktop figure from the exact retained revision, including older
    /// extractions and trashed files.
    pub async fn extraction_figure(
        &self,
        collection: NamespaceId,
        file_id: &str,
        revision: &str,
        occurrence: usize,
    ) -> Result<FigurePayload, ResearchError> {
        let (_, root) = self
            .reader_record(collection, file_id, Some(revision))
            .await?;
        self.figure_payload(
            collection,
            file_id,
            root.expect("named extraction"),
            occurrence,
        )
        .await
    }

    /// Stream a member's original without requiring an extraction to be local.
    /// When a root is named, the catalog must retain it for this source and
    /// trash does not prevent opening the original.
    pub async fn original(
        &self,
        collection: NamespaceId,
        file_id: &str,
        revision: Option<&str>,
    ) -> Result<FileOriginal, ResearchError> {
        let (record, root) = self.reader_record(collection, file_id, revision).await?;
        if revision.is_none() && !record.is_active() {
            return Err(ResearchError::NotFound {
                file_id: file_id.to_owned(),
            });
        }
        let (len, reader) = self
            .storage
            .source_reader(collection, file_id, root)
            .await?
            .ok_or_else(|| waiting(file_id))?;
        Ok(FileOriginal {
            name: record.name,
            len,
            reader,
        })
    }

    // =====================================================================
    // Shared resolution
    // =====================================================================

    /// A figure and its source revision from an active file’s main extraction.
    pub async fn figure(
        &self,
        collection: NamespaceId,
        file_id: &str,
        occurrence: usize,
    ) -> Result<(String, FigurePayload), ResearchError> {
        let (_, root) = self.main_extraction(collection, file_id).await?;
        let payload = self
            .figure_payload(collection, file_id, root, occurrence)
            .await?;
        Ok((root.to_hex(), payload))
    }

    async fn figure_payload(
        &self,
        collection: NamespaceId,
        file_id: &str,
        root: Hash,
        occurrence: usize,
    ) -> Result<FigurePayload, ResearchError> {
        let resources = self
            .storage
            .artifact_resources(collection, file_id, root)
            .await?
            .ok_or_else(|| waiting(file_id))?;
        let Some(figure) = figures(&resources).nth(occurrence) else {
            return Err(ResearchError::InvalidRange {
                message: format!(
                    "file {file_id} has {} figure(s); occurrence {occurrence} is not one",
                    figures(&resources).count()
                ),
            });
        };

        self.load_figure(file_id, figure).await
    }

    /// Open a passage's local image destination in its original revision.
    pub(crate) async fn passage_figure(
        &self,
        collection: NamespaceId,
        file_id: &str,
        revision: &str,
        href: &str,
    ) -> Result<(usize, FigurePayload), ResearchError> {
        let (record, root) = self
            .reader_record(collection, file_id, Some(revision))
            .await?;
        if !record.is_active() {
            return Err(ResearchError::NotFound {
                file_id: file_id.to_owned(),
            });
        }
        let resources = self
            .storage
            .artifact_resources(collection, file_id, root.expect("named extraction"))
            .await?
            .ok_or_else(|| waiting(file_id))?;
        let (occurrence, figure) = figures(&resources)
            .enumerate()
            .find(|(_, figure)| figure.metadata.href == href)
            .ok_or_else(|| ResearchError::InvalidRange {
                message: "This image is not available in the extraction".into(),
            })?;
        Ok((occurrence, self.load_figure(file_id, figure).await?))
    }

    async fn load_figure(
        &self,
        file_id: &str,
        figure: &ResourceRef,
    ) -> Result<FigurePayload, ResearchError> {
        let bytes = self
            .storage
            .blob_by_hash(figure.blob)
            .await?
            .ok_or_else(|| waiting(file_id))?;
        Ok(FigurePayload {
            mime: figure.metadata.mime.clone(),
            bytes,
        })
    }

    /// A named root can arrive before membership. Do not confuse an entry
    /// still syncing with a missing file or an unretained revision.
    async fn reader_record(
        &self,
        collection: NamespaceId,
        file_id: &str,
        revision: Option<&str>,
    ) -> Result<(FileRecord, Option<Hash>), ResearchError> {
        let (member, root) = self
            .storage
            .reader_entries(collection, file_id, revision)
            .await?;
        let Some(member) = member else {
            return Err(if root.is_some() {
                waiting(file_id)
            } else {
                ResearchError::NotFound {
                    file_id: file_id.to_owned(),
                }
            });
        };
        if let (Some(revision), None) = (revision, root) {
            return Err(ResearchError::ArtifactNotFound {
                file_id: file_id.to_owned(),
                revision: revision.to_owned(),
            });
        }
        let record = self
            .storage
            .read_record(member)
            .await?
            .ok_or_else(|| waiting(file_id))?;
        Ok((record, root))
    }

    /// Resolve the main extraction of an active file.
    async fn main_extraction(
        &self,
        collection: NamespaceId,
        file_id: &str,
    ) -> Result<(FileRecord, Hash), ResearchError> {
        let missing = || ResearchError::NotFound {
            file_id: file_id.to_owned(),
        };
        let head = self
            .storage
            .file_head(collection, file_id)
            .await?
            .ok_or_else(missing)?;
        let record = head.record.ok_or_else(|| waiting(file_id))?;
        if !record.is_active() {
            return Err(missing());
        }
        let selection = match head.selection {
            Selection::Absent => {
                return Err(ResearchError::NotExtracted {
                    file_id: file_id.to_string(),
                    message: "no extraction has been selected for it".to_string(),
                })
            }
            Selection::Waiting => return Err(waiting(file_id)),
            Selection::Known(selection) => selection,
        };
        Ok((record, selection.root.parse().map_err(anyhow::Error::from)?))
    }

    /// Resolve an active file's current evidence.
    async fn ready_file(
        &self,
        collection: NamespaceId,
        file_id: &str,
    ) -> Result<(FileRecord, String, Evidence), ResearchError> {
        let (record, root) = self.main_extraction(collection, file_id).await?;
        let evidence = self
            .storage
            .artifact_evidence(collection, file_id, root)
            .await?
            .ok_or_else(|| waiting(file_id))?;
        Ok((record, root.to_hex(), evidence))
    }
}

// A response that observed a stale result is incomplete even if reconciliation
// finishes before the response is returned. Keep stronger health restrictions.
fn mark_incomplete(state: &mut SearchState) {
    if matches!(state, SearchState::Ready | SearchState::Updating) {
        *state = SearchState::Incomplete;
    }
}

fn waiting(file_id: &str) -> ResearchError {
    ResearchError::WaitingForContent {
        file_id: file_id.to_string(),
    }
}

fn figures(resources: &[ResourceRef]) -> impl Iterator<Item = &ResourceRef> {
    resources
        .iter()
        .filter(|resource| resource.metadata.role == "figure")
}

fn figure_handles(resources: &[ResourceRef]) -> Vec<FigureHandle> {
    figures(resources)
        .enumerate()
        .map(|(occurrence, figure)| FigureHandle {
            occurrence,
            href: figure.metadata.href.clone(),
            mime: figure.metadata.mime.clone(),
        })
        .collect()
}

/// Build the listing from the two published records, without opening the extraction.
pub(crate) fn summary_of(head: &FileHead) -> FileSummary {
    let membership = head
        .record
        .as_ref()
        .map(|record| MembershipView::from(&record.membership));

    let status = match (&head.record, &head.selection) {
        (Some(_), Selection::Known(selection)) => FileStatus::Selected {
            mime: selection.mime.clone(),
        },
        _ => FileStatus::WaitingForContent,
    };

    FileSummary {
        id: head.id.clone(),
        name: head.record.as_ref().map(|record| record.name.clone()),
        membership,
        imported_by: head
            .record
            .as_ref()
            .map(|record| record.imported_by.to_string()),
        imported_at: head
            .record
            .as_ref()
            .map(|record| record.imported_at.clone()),
        status,
        partially_indexed: None,
    }
}

/// Build a citable passage from an indexed or directly read extraction.
pub(crate) fn window(
    text: &str,
    file_name: &str,
    collection_id: &str,
    file_id: &str,
    revision: &str,
    Range { start, end }: Range<usize>,
    highlight: Option<Range<usize>>,
) -> Result<Passage, ResearchError> {
    if start > text.len()
        || end > text.len()
        || start > end
        || !text.is_char_boundary(start)
        || !text.is_char_boundary(end)
    {
        return Err(ResearchError::InvalidRange {
            message: format!(
                "bytes {start}..{end} are not a range of the {}-byte text",
                text.len()
            ),
        });
    }

    let highlight = highlight.map(|range| {
        let highlight_start = range.start.clamp(start, end);
        let highlight_end = range.end.clamp(highlight_start, end);
        text.floor_char_boundary(highlight_start) - start
            ..text.ceil_char_boundary(highlight_end) - start
    });

    Ok(Passage {
        citation: Citation {
            collection_id: collection_id.to_string(),
            file_id: file_id.to_string(),
            file_name: file_name.to_string(),
            revision: revision.to_string(),
            start_byte: start,
            end_byte: end,
        },
        segments: vec![EvidenceSegment {
            text: text[start..end].to_owned(),
            handle: None,
            image: None,
        }],
        highlight,
        total_bytes: text.len(),
        has_more_before: start > 0,
        has_more_after: end < text.len(),
    })
}
