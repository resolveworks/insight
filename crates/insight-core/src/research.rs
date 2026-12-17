//! Scoped research tools and the desktop document reader.
//!
//! Tools and search are restricted to active documents and their selected
//! extractions. The desktop reader can also open a named, retained extraction
//! by its exact collection, source and root, regardless of selection or trash.
//! All offsets are UTF-8 bytes of the Markdown of one immutable root.

use std::ops::Range;
use std::sync::Arc;

use anyhow::Result;
use iroh_blobs::{api::blobs::BlobReader, Hash};
use iroh_docs::NamespaceId;
use serde::{Deserialize, Serialize};

use crate::extraction::Diagnostics;
use crate::pipeline::{Pipeline, SearchCoverage, SearchState};
use crate::search::{self, SearchParams};
use crate::storage::{
    DocumentHead, DocumentRecord, Evidence, Membership, ResourceRef, Selection, Storage,
};
use crate::AppState;

/// The collection, document, revision and byte range one passage came from.
///
/// The revision is the immutable artifact root that holds the evidence text,
/// so a citation is only ever resolved against the exact bytes it was taken
/// from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Citation {
    /// The collection the document belongs to.
    pub collection_id: String,
    /// The document's original hash.
    pub document_id: String,
    /// The document's filename at the time it was read.
    pub document_name: String,
    /// The artifact root the evidence was read from.
    pub revision: String,
    /// Start byte of the cited text (inclusive).
    pub start_byte: usize,
    /// End byte of the cited text (exclusive).
    pub end_byte: usize,
}

/// A run of displayed text, marked when it is the cited part of a passage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextSegment {
    /// The text to display.
    pub text: String,
    /// Whether this run is the cited text.
    pub highlight: bool,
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

/// A bounded passage of one document, with everything needed to show it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Passage {
    /// Where exactly this passage came from.
    pub citation: Citation,
    /// The passage's text, split at the cited range.
    pub segments: Vec<TextSegment>,
    /// Total evidence text length in bytes.
    pub total_bytes: usize,
    /// Whether text exists before the passage.
    pub has_more_before: bool,
    /// Whether text exists after the passage.
    pub has_more_after: bool,
    /// Figure handles are available on a direct read, not on search previews.
    pub figures: Vec<FigureHandle>,
}

impl Passage {
    /// The exact location and text of this passage's highlighted search match.
    pub fn quote(&self) -> Option<(Citation, &str)> {
        let mut start_byte = self.citation.start_byte;
        for segment in &self.segments {
            let end_byte = start_byte + segment.text.len();
            if segment.highlight {
                return Some((
                    Citation {
                        start_byte,
                        end_byte,
                        ..self.citation.clone()
                    },
                    &segment.text,
                ));
            }
            start_byte = end_byte;
        }
        None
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

/// Whether a document is an active member, for display.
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

/// Document membership and import metadata for the desktop reader.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentMetadata {
    /// The basename the original was imported under.
    pub name: String,
    /// Whether the document is active or trashed.
    pub membership: MembershipView,
    /// Author that imported the original.
    pub imported_by: String,
    /// RFC 3339 import timestamp.
    pub imported_at: String,
}

impl From<DocumentRecord> for DocumentMetadata {
    fn from(record: DocumentRecord) -> Self {
        Self {
            name: record.name,
            membership: MembershipView::from(&record.membership),
            imported_by: record.imported_by.to_string(),
            imported_at: record.imported_at,
        }
    }
}

/// What a reader can honestly say about a document's content right now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum DocumentStatus {
    /// The document is known, but content it needs has not arrived yet: its
    /// membership record, or the extraction an import or a peer published.
    WaitingForContent,
    /// The document's extraction is published, but its artifact is not
    /// complete locally.
    WaitingForEvidence,
    /// The document's extraction is published and readable.
    Ready {
        /// The MIME type the extractor detected for the original.
        mime: String,
    },
}

/// One document as a listing reports it.
///
/// `name` and `membership` are `None` while the membership record's content is
/// still arriving; a document is never shown with a false blank name or a
/// fabricated state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentSummary {
    /// The document's original hash.
    pub id: String,
    /// The basename the original was imported under.
    pub name: Option<String>,
    /// Whether the document is an active member.
    pub membership: Option<MembershipView>,
    /// Author that imported the original.
    pub imported_by: Option<String>,
    /// RFC 3339 import timestamp.
    pub imported_at: Option<String>,
    /// What is known about the document's extraction.
    pub status: DocumentStatus,
    /// Whether the document is indexed with only partial search coverage.
    /// `None` when the selected extraction is not searchable.
    pub partially_indexed: Option<bool>,
}

impl DocumentSummary {
    /// Whether this document is an active member.
    pub fn is_active(&self) -> bool {
        matches!(self.membership, Some(MembershipView::Active))
    }
}

/// A preview of the visible documents in the local catalog.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentPage {
    /// Count in the catalog snapshot, before the preview limit and storage checks.
    pub total: usize,
    /// Preview rows still visible in storage.
    pub documents: Vec<DocumentSummary>,
    /// Completeness of the local search projection used by this preview.
    pub coverage: SearchCoverage,
}

/// A document's complete canonical extraction for the desktop reader.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentExtraction {
    /// The document this extraction describes.
    pub document_id: String,
    /// The document's membership and import metadata.
    pub document: DocumentMetadata,
    /// The exact root of the Markdown returned here.
    pub revision: String,
    /// The selected extraction's root, if its selection is readable.
    pub current_revision: Option<String>,
    /// When this exact extraction run completed.
    pub created_at: String,
    /// The verbatim canonical Markdown.
    pub markdown: String,
    /// Figures in document order, one per occurrence.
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
pub struct DocumentOriginal {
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
    /// The document's original hash.
    pub document_id: String,
    /// The filename.
    pub document_name: String,
    /// The evidence revision the offsets belong to.
    pub revision: String,
    /// Relevance score.
    pub score: f64,
    /// Whether part of the document is outside the search index's coverage.
    pub partially_indexed: bool,
    /// Number of keyword matches in the body, including partial matches.
    pub match_count: usize,
    /// Best body preview, or the opening if only the filename matched.
    pub passage: Passage,
}

/// A ranked search over one collection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchResponse {
    /// Count in the index snapshot, before the limit and storage checks.
    pub total_hits: usize,
    /// Next ranked document offset, before filtering stale results.
    pub next_offset: Option<usize>,
    /// The returned documents in rank order.
    pub hits: Vec<SearchHit>,
    /// Completeness of the local search projection used by this query.
    pub coverage: SearchCoverage,
}

/// A page of literal matches in one extraction, in document order.
pub struct FindPage {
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

    /// The document is not an active member of the collection.
    #[error("document {document_id} is not in this collection")]
    NotFound {
        /// The document that was asked for.
        document_id: String,
    },

    /// The document has no readable extraction.
    #[error("document {document_id} has no readable extraction: {message}")]
    NotExtracted {
        /// The document that was asked for.
        document_id: String,
        /// What the collection records instead.
        message: String,
    },

    /// The document's evidence bytes have not been downloaded yet.
    #[error("document {document_id}'s content has not been downloaded yet")]
    WaitingForContent {
        /// The document that was asked for.
        document_id: String,
    },

    /// The citation was taken from evidence that is no longer current.
    #[error(
        "the citation names revision {revision} of document {document_id}, which is no longer its evidence"
    )]
    StaleRevision {
        /// The document that was cited.
        document_id: String,
        /// The revision the citation named.
        revision: String,
    },

    /// No retained extraction is cataloged at this collection, source and root.
    #[error("revision {revision} of document {document_id} is not retained in this collection")]
    ArtifactNotFound {
        /// The document whose extraction was requested.
        document_id: String,
        /// The exact root the caller named.
        revision: String,
    },

    /// A literal find needs a bounded, nonempty string.
    #[error("find text must be nonblank and at most 256 UTF-8 bytes")]
    InvalidFindText,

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
pub const FIND_LIMIT: usize = 25;
/// Bytes of surrounding text on each side of a literal occurrence.
const FIND_CONTEXT_BYTES: usize = 200;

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

    pub(crate) async fn search_coverage(&self, collection_id: &str) -> SearchCoverage {
        self.search_snapshot(collection_id).await.0
    }

    /// Sample terms only from verified search. Unlike individual hits, term
    /// counts cannot be checked against storage if coverage changes mid-scan.
    pub(crate) async fn collection_terms(
        &self,
        collection_id: &str,
        limit: usize,
    ) -> Result<Option<Vec<search::TermFrequency>>> {
        let snapshot = self.search_snapshot(collection_id).await;
        let coverage = snapshot.0;
        if coverage.catalog != SearchState::Ready || coverage.evidence != SearchState::Ready {
            return Ok(None);
        }

        // Computing frequencies scans the index vocabulary even for a short sample.
        let index = self.index.clone();
        let collection = collection_id.to_owned();
        let terms = tokio::task::spawn_blocking(move || {
            search::get_collection_terms(&index, &collection, limit)
        })
        .await??;
        Ok((snapshot == self.search_snapshot(collection_id).await).then_some(terms))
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
    // Listing
    // =====================================================================

    /// Preview the same catalog as Documents. Only recheck the first `limit`
    /// candidates against iroh: a stale row must not disclose a trashed name
    /// or report coverage for a selection that has since changed.
    pub async fn documents(
        &self,
        collection: NamespaceId,
        limit: usize,
    ) -> Result<DocumentPage, ResearchError> {
        let collection_id = collection.to_string();
        let snapshot = self.search_snapshot(&collection_id).await;
        let mut coverage = snapshot.0;
        let index = self.index_for(coverage.catalog)?;
        let catalog = search::catalog_window(index, &collection_id, false, "", 0, limit, None)?;
        let ids: Vec<_> = catalog
            .documents
            .iter()
            .map(|row| row.id.as_str())
            .collect();
        let heads = self
            .storage
            .document_heads_for(collection, &ids)
            .await?
            .into_iter()
            .collect::<Result<Vec<_>, _>>()?;
        let indexed = if self.index_for(coverage.evidence).is_ok() {
            Some(search::extractions_index_coverage(
                index,
                &collection_id,
                heads
                    .iter()
                    .flatten()
                    .filter_map(|head| Some((head.id.as_str(), searchable_revision(head)?))),
            )?)
        } else {
            None
        };
        let mut stale = Vec::new();
        let mut documents = Vec::with_capacity(heads.len());
        for (row, head) in catalog.documents.iter().zip(heads) {
            // A membership entry whose body is still arriving stays visible.
            let Some(head) =
                head.filter(|head| head.record.as_ref().is_none_or(DocumentRecord::is_active))
            else {
                mark_incomplete(&mut coverage.catalog);
                if row.partially_indexed.is_some() {
                    mark_incomplete(&mut coverage.evidence);
                }
                stale.push(row.id.as_str());
                continue;
            };
            let available = self.storage.evidence_available(&head).await?;
            let mut summary = summary_of(&head, available);
            let catalog_stale = summary.name != row.name
                || summary.membership != row.membership
                || summary.imported_by != row.imported_by
                || summary.imported_at != row.imported_at
                || summary.status != row.status;
            let mut evidence_stale = false;
            if let Some(indexed) = &indexed {
                let expected = available && searchable_revision(&head).is_some();
                summary.partially_indexed = if expected {
                    indexed.get(&head.id).copied()
                } else {
                    None
                };
                evidence_stale = (expected && summary.partially_indexed.is_none())
                    || row.partially_indexed != summary.partially_indexed
                    || (row.partially_indexed.is_some() && row.name != summary.name);
            }
            if catalog_stale {
                mark_incomplete(&mut coverage.catalog);
            }
            if evidence_stale {
                mark_incomplete(&mut coverage.evidence);
            }
            if catalog_stale || evidence_stale {
                stale.push(row.id.as_str());
            }
            documents.push(summary);
        }
        for id in stale {
            self.pipeline.stale_result(collection, id).await;
        }
        if snapshot != self.search_snapshot(&collection_id).await {
            mark_incomplete(&mut coverage.catalog);
            mark_incomplete(&mut coverage.evidence);
        }
        Ok(DocumentPage {
            total: catalog.total,
            documents,
            coverage,
        })
    }

    // =====================================================================
    // Search
    // =====================================================================

    /// Ranked search over one collection's active, ready documents.
    /// `offset` and `limit` count documents, not matching passages.
    ///
    /// Each hit is re-checked against storage: a document that has been
    /// trashed, whose selection changed, or whose artifact is not local is not
    /// returned.
    pub async fn search(
        &self,
        collection: NamespaceId,
        query: &str,
        offset: usize,
        limit: usize,
    ) -> Result<SearchResponse, ResearchError> {
        let collection_id = collection.to_string();
        let snapshot = self.search_snapshot(&collection_id).await;
        let mut coverage = snapshot.0;
        let results = search::search_index(
            self.index_for(coverage.evidence)?,
            SearchParams {
                query,
                limit: limit.min(MAX_SEARCH_HITS),
                offset,
                collection_id: &collection_id,
            },
        )?;

        // Stale candidates still consumed a position in milli's ranked page.
        let end = offset + results.hits.len();
        let next_offset = (!results.hits.is_empty() && end < results.total_hits).then_some(end);
        let mut hits = Vec::with_capacity(results.hits.len());
        for hit in results.hits {
            let (record, revision, evidence) = match self
                .ready_document(collection, &hit.document_id, Some(&hit.result_revision))
                .await
            {
                Ok(resolved) => resolved,
                // A hidden document and content that is not here are not
                // disclosed; a storage failure is not a verdict about the
                // query.
                Err(
                    ResearchError::NotFound { .. }
                    | ResearchError::NotExtracted { .. }
                    | ResearchError::WaitingForContent { .. }
                    | ResearchError::StaleRevision { .. },
                ) => {
                    mark_incomplete(&mut coverage.evidence);
                    self.pipeline
                        .stale_result(collection, &hit.document_id)
                        .await;
                    continue;
                }
                Err(error) => return Err(error),
            };
            if record.name != hit.document_name {
                mark_incomplete(&mut coverage.evidence);
                self.pipeline
                    .stale_result(collection, &hit.document_id)
                    .await;
                continue;
            }

            let (start, end, quote) = match hit.excerpt {
                Some(excerpt) => (excerpt.start_byte, excerpt.end_byte, Some(excerpt.quote)),
                None => (
                    0,
                    evidence.text.floor_char_boundary(search::EXCERPT_BYTES),
                    None,
                ),
            };
            let passage = window(
                &evidence.text,
                &record.name,
                &collection_id,
                &hit.document_id,
                &revision,
                start,
                end,
                quote,
            )?;

            hits.push(SearchHit {
                document_id: hit.document_id,
                document_name: record.name,
                revision,
                score: search::compute_hit_score(&hit.scores),
                partially_indexed: hit.partially_indexed,
                match_count: hit.match_count,
                passage,
            });
        }

        if snapshot != self.search_snapshot(&collection_id).await {
            mark_incomplete(&mut coverage.evidence);
        }
        Ok(SearchResponse {
            total_hits: results.total_hits,
            next_offset,
            hits,
            coverage,
        })
    }

    // =====================================================================
    // Reading
    // =====================================================================

    /// Find a literal string, ignoring case, in the full selected extraction.
    /// A page counts non-overlapping occurrences, not bytes or index positions.
    pub async fn find(
        &self,
        collection: NamespaceId,
        document_id: &str,
        revision: Option<&str>,
        query: &str,
        offset: usize,
    ) -> Result<FindPage, ResearchError> {
        if query.trim().is_empty() || query.len() > 256 {
            return Err(ResearchError::InvalidFindText);
        }
        let (record, revision, evidence) = self
            .ready_document(collection, document_id, revision)
            .await?;
        let collection_id = collection.to_string();
        let text = &evidence.text;
        // Lowercasing the document can change its byte offsets. Match against
        // the original instead; punctuation in the query is always literal.
        let pattern = regex::RegexBuilder::new(&regex::escape(query))
            .case_insensitive(true)
            .build()
            .map_err(anyhow::Error::from)?;
        let mut matches = pattern.find_iter(text).skip(offset);
        let passages = matches
            .by_ref()
            .take(FIND_LIMIT)
            .map(|found| {
                let start =
                    text.ceil_char_boundary(found.start().saturating_sub(FIND_CONTEXT_BYTES));
                let end = text.floor_char_boundary(found.end() + FIND_CONTEXT_BYTES);
                window(
                    text,
                    &record.name,
                    &collection_id,
                    document_id,
                    &revision,
                    start,
                    end,
                    Some(found.range()),
                )
            })
            .collect::<Result<Vec<_>, _>>()?;
        let next_offset = matches.next().map(|_| offset + passages.len());
        Ok(FindPage {
            passages,
            next_offset,
        })
    }

    /// Read a bounded window of a document's current evidence.
    ///
    /// `revision` is checked when the caller has one: offsets are never applied
    /// to another extraction.
    pub async fn read(
        &self,
        collection: NamespaceId,
        document_id: &str,
        revision: Option<&str>,
        start_byte: usize,
        max_bytes: usize,
    ) -> Result<Passage, ResearchError> {
        let (record, revision, evidence) = self
            .ready_document(collection, document_id, revision)
            .await?;

        let max_bytes = max_bytes.clamp(1, MAX_PASSAGE_BYTES);
        let end = evidence
            .text
            .floor_char_boundary(start_byte.saturating_add(max_bytes));

        let mut passage = window(
            &evidence.text,
            &record.name,
            &collection.to_string(),
            document_id,
            &revision,
            start_byte,
            end,
            None,
        )?;
        passage.figures = figure_handles(&evidence.resources);
        Ok(passage)
    }

    // =====================================================================
    // Desktop reader
    // =====================================================================

    /// One active or trashed document's metadata, without its selection or evidence.
    pub async fn document(
        &self,
        collection: NamespaceId,
        document_id: &str,
    ) -> Result<DocumentMetadata, ResearchError> {
        let (record, _) = self.reader_record(collection, document_id, None).await?;
        Ok(record.into())
    }

    /// The full extraction, either current and active or explicitly named.
    /// Ranges are checked against the exact named Markdown, without a passage
    /// limit, and never applied to the current extraction implicitly.
    pub async fn extraction(
        &self,
        collection: NamespaceId,
        document_id: &str,
        revision: Option<&str>,
        ranges: &[ExtractionRange],
    ) -> Result<DocumentExtraction, ResearchError> {
        if revision.is_none() && !ranges.is_empty() {
            return Err(ResearchError::InvalidRange {
                message: "citation ranges require an explicit extraction revision".to_string(),
            });
        }
        let (record, root, current_revision) = if let Some(revision) = revision {
            let (record, root) = self
                .reader_record(collection, document_id, Some(revision))
                .await?;
            let current = self
                .storage
                .selected_revision(collection, document_id)
                .await?;
            (record, root.expect("named extraction"), current)
        } else {
            let (record, root) = self
                .checked_selection(collection, document_id, None)
                .await?;
            (record, root, Some(root.to_hex()))
        };
        let evidence = self
            .storage
            .artifact_evidence(collection, document_id, root)
            .await?
            .ok_or_else(|| waiting(document_id))?;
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
        Ok(DocumentExtraction {
            document_id: document_id.to_owned(),
            document: record.into(),
            revision: root.to_hex(),
            current_revision,
            created_at: evidence.created_at,
            markdown: evidence.text,
            figures: figure_handles(&evidence.resources),
            diagnostics: evidence.diagnostics,
        })
    }

    /// A desktop figure from the exact retained revision, including older
    /// extractions and trashed documents.
    pub async fn extraction_figure(
        &self,
        collection: NamespaceId,
        document_id: &str,
        revision: &str,
        occurrence: usize,
    ) -> Result<FigurePayload, ResearchError> {
        let (_, root) = self
            .reader_record(collection, document_id, Some(revision))
            .await?;
        self.figure_payload(
            collection,
            document_id,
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
        document_id: &str,
        revision: Option<&str>,
    ) -> Result<DocumentOriginal, ResearchError> {
        let (record, root) = self
            .reader_record(collection, document_id, revision)
            .await?;
        if revision.is_none() && !record.is_active() {
            return Err(ResearchError::NotFound {
                document_id: document_id.to_owned(),
            });
        }
        let (len, reader) = self
            .storage
            .source_reader(collection, document_id, root)
            .await?
            .ok_or_else(|| waiting(document_id))?;
        Ok(DocumentOriginal {
            name: record.name,
            len,
            reader,
        })
    }

    // =====================================================================
    // Shared resolution
    // =====================================================================

    /// A figure and its resolved revision from the current extraction of an
    /// active document. If supplied, `revision` must match that extraction.
    pub async fn figure(
        &self,
        collection: NamespaceId,
        document_id: &str,
        revision: Option<&str>,
        occurrence: usize,
    ) -> Result<(String, FigurePayload), ResearchError> {
        let (_, root) = self
            .checked_selection(collection, document_id, revision)
            .await?;
        let payload = self
            .figure_payload(collection, document_id, root, occurrence)
            .await?;
        Ok((root.to_hex(), payload))
    }

    async fn figure_payload(
        &self,
        collection: NamespaceId,
        document_id: &str,
        root: Hash,
        occurrence: usize,
    ) -> Result<FigurePayload, ResearchError> {
        let resources = self
            .storage
            .artifact_resources(collection, document_id, root)
            .await?
            .ok_or_else(|| waiting(document_id))?;
        let Some(figure) = figures(&resources).nth(occurrence) else {
            return Err(ResearchError::InvalidRange {
                message: format!(
                    "document {document_id} has {} figure(s); occurrence {occurrence} is not one",
                    figures(&resources).count()
                ),
            });
        };

        let bytes = self
            .storage
            .blob_by_hash(figure.blob)
            .await?
            .ok_or_else(|| waiting(document_id))?;
        Ok(FigurePayload {
            mime: figure.metadata.mime.clone(),
            bytes,
        })
    }

    /// A named root can arrive before membership. Do not confuse an entry
    /// still syncing with a missing document or an unretained revision.
    async fn reader_record(
        &self,
        collection: NamespaceId,
        document_id: &str,
        revision: Option<&str>,
    ) -> Result<(DocumentRecord, Option<Hash>), ResearchError> {
        let (member, root) = self
            .storage
            .reader_entries(collection, document_id, revision)
            .await?;
        let Some(member) = member else {
            return Err(if root.is_some() {
                waiting(document_id)
            } else {
                ResearchError::NotFound {
                    document_id: document_id.to_owned(),
                }
            });
        };
        if let (Some(revision), None) = (revision, root) {
            return Err(ResearchError::ArtifactNotFound {
                document_id: document_id.to_owned(),
                revision: revision.to_owned(),
            });
        }
        let record = self
            .storage
            .read_record(member)
            .await?
            .ok_or_else(|| waiting(document_id))?;
        Ok((record, root))
    }

    /// Resolve active membership and the current extraction, checking the
    /// caller's revision before any offsets or figure occurrences are used.
    async fn checked_selection(
        &self,
        collection: NamespaceId,
        document_id: &str,
        revision: Option<&str>,
    ) -> Result<(DocumentRecord, Hash), ResearchError> {
        let missing = || ResearchError::NotFound {
            document_id: document_id.to_owned(),
        };
        let head = self
            .storage
            .document_head(collection, document_id)
            .await?
            .ok_or_else(missing)?;
        let record = head.record.ok_or_else(|| waiting(document_id))?;
        if !record.is_active() {
            return Err(missing());
        }
        let selection = match head.selection {
            Selection::Absent => {
                return Err(ResearchError::NotExtracted {
                    document_id: document_id.to_string(),
                    message: "no extraction has been selected for it".to_string(),
                })
            }
            Selection::Waiting => return Err(waiting(document_id)),
            Selection::Known(selection) => selection,
        };
        if let Some(expected) = revision.filter(|expected| *expected != selection.root) {
            return Err(ResearchError::StaleRevision {
                document_id: document_id.to_string(),
                revision: expected.to_string(),
            });
        }
        Ok((record, selection.root.parse().map_err(anyhow::Error::from)?))
    }

    /// Resolve an active document's current evidence.
    async fn ready_document(
        &self,
        collection: NamespaceId,
        document_id: &str,
        revision: Option<&str>,
    ) -> Result<(DocumentRecord, String, Evidence), ResearchError> {
        let (record, root) = self
            .checked_selection(collection, document_id, revision)
            .await?;
        let evidence = self
            .storage
            .artifact_evidence(collection, document_id, root)
            .await?
            .ok_or_else(|| waiting(document_id))?;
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

fn waiting(document_id: &str) -> ResearchError {
    ResearchError::WaitingForContent {
        document_id: document_id.to_string(),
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

/// The revision that can qualify for Research, subject to local availability.
fn searchable_revision(head: &DocumentHead) -> Option<&str> {
    head.selection.revision().filter(|_| head.is_active())
}

/// Build one document's listing summary.
///
/// `evidence_available` is whether the selected extraction's whole artifact is
/// complete locally. Search coverage is supplied separately by the index.
pub(crate) fn summary_of(head: &DocumentHead, evidence_available: bool) -> DocumentSummary {
    let membership = head
        .record
        .as_ref()
        .map(|record| MembershipView::from(&record.membership));

    let status = match (&head.record, &head.selection) {
        (Some(_), Selection::Known(selection)) if evidence_available => DocumentStatus::Ready {
            mime: selection.mime.clone(),
        },
        (Some(_), Selection::Known(_)) => DocumentStatus::WaitingForEvidence,
        _ => DocumentStatus::WaitingForContent,
    };

    DocumentSummary {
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

/// Build a passage for the byte window `[start, end)` of `text`.
#[allow(clippy::too_many_arguments)]
fn window(
    text: &str,
    document_name: &str,
    collection_id: &str,
    document_id: &str,
    revision: &str,
    start: usize,
    end: usize,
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
        (
            text.floor_char_boundary(highlight_start),
            text.ceil_char_boundary(highlight_end),
        )
    });

    let mut segments = Vec::new();
    match highlight {
        Some((highlight_start, highlight_end)) => {
            if highlight_start > start {
                segments.push(TextSegment {
                    text: text[start..highlight_start].to_string(),
                    highlight: false,
                });
            }
            segments.push(TextSegment {
                text: text[highlight_start..highlight_end].to_string(),
                highlight: true,
            });
            if highlight_end < end {
                segments.push(TextSegment {
                    text: text[highlight_end..end].to_string(),
                    highlight: false,
                });
            }
        }
        None => segments.push(TextSegment {
            text: text[start..end].to_string(),
            highlight: false,
        }),
    }

    Ok(Passage {
        citation: Citation {
            collection_id: collection_id.to_string(),
            document_id: document_id.to_string(),
            document_name: document_name.to_string(),
            revision: revision.to_string(),
            start_byte: start,
            end_byte: end,
        },
        segments,
        total_bytes: text.len(),
        has_more_before: start > 0,
        has_more_after: end < text.len(),
        figures: Vec::new(),
    })
}
