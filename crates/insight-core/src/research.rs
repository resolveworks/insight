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
use tokio::sync::RwLock;

use crate::extraction::Diagnostics;
use crate::pipeline::{Pipeline, SearchCoverage, SearchState};
use crate::search::{self, SearchParams};
use crate::storage::{
    DocumentHead, DocumentRecord, Evidence, FigureRef, Membership, ResultState, Storage,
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

/// A figure of an extraction revision, addressed by occurrence.
///
/// The occurrence is the extractor's image index: the canonical Markdown
/// references the same image as `image_<occurrence>.<format>`. The format is
/// the extractor's own (for example `jpeg`), which `mime` cannot reconstruct,
/// so it is left where the canonical text carries it. Figures are addressed by
/// occurrence because it is the one handle the stored evidence and the
/// canonical text both carry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FigureHandle {
    /// The figure's occurrence index within the document's evidence.
    pub occurrence: usize,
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
    /// The document's figures in occurrence order, so a figure stays
    /// discoverable from any passage.
    pub figures: Vec<FigureHandle>,
}

impl Passage {
    /// The cited text, verbatim.
    pub fn quote(&self) -> String {
        self.segments
            .iter()
            .filter(|segment| segment.highlight)
            .map(|segment| segment.text.as_str())
            .collect()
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
    /// The filename.
    pub name: String,
    /// The exact root of the Markdown returned here.
    pub revision: String,
    /// The selected extraction's root, if its selection is readable.
    pub current_revision: Option<String>,
    /// The MIME type the extractor detected for the original.
    pub mime: String,
    /// The verbatim canonical Markdown.
    pub markdown: String,
    /// Figures in document order, one per occurrence.
    pub figures: Vec<FigureHandle>,
    /// How the text was produced and what could not be read.
    pub diagnostics: Diagnostics,
    /// Whether search coverage is partial for this revision, if indexed.
    pub partially_indexed: Option<bool>,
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
    /// The passage the hit points at: the match with bounded context, or the
    /// start of the document for a filename-only hit.
    pub passage: Passage,
    /// The exact matched text, when the body matched. `None` for a
    /// filename-only hit, which has no body quote.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quote: Option<Citation>,
}

/// A ranked search over one collection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchResponse {
    /// Count in the index snapshot, before the limit and storage checks.
    pub total_hits: usize,
    /// The returned hits.
    pub hits: Vec<SearchHit>,
    /// Completeness of the local search projection used by this query.
    pub coverage: SearchCoverage,
}

/// Why a scoped read could not be served.
#[derive(Debug, thiserror::Error)]
pub enum ResearchError {
    /// Search cannot use the index until initial verification finishes.
    #[error("the local search index is still being checked; results are not available yet")]
    SearchChecking,

    /// There is no usable local index for this operation.
    #[error("the local search index is unavailable")]
    SearchUnavailable,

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

impl ResearchError {
    /// The document the failure is about, when it is about one.
    pub fn document_id(&self) -> Option<&str> {
        match self {
            Self::NotFound { document_id }
            | Self::NotExtracted { document_id, .. }
            | Self::WaitingForContent { document_id }
            | Self::StaleRevision { document_id, .. }
            | Self::ArtifactNotFound { document_id, .. } => Some(document_id),
            Self::SearchChecking
            | Self::SearchUnavailable
            | Self::InvalidRange { .. }
            | Self::Storage(_) => None,
        }
    }
}

/// The scoped operations over storage and its optional search projection.
#[derive(Clone)]
pub struct Research {
    /// The local search index.
    index: Option<Arc<milli::Index>>,
    pipeline: Option<Arc<Pipeline>>,
    /// The collection storage.
    pub storage: Arc<RwLock<Storage>>,
}

/// Largest window a single read returns.
pub const MAX_PASSAGE_BYTES: usize = 32 * 1024;

/// Largest number of ranked hits one search returns.
pub const MAX_SEARCH_HITS: usize = 50;

impl Research {
    /// Build the operations over a search index and storage.
    pub fn new(index: Arc<milli::Index>, storage: Arc<RwLock<Storage>>) -> Self {
        Self {
            index: Some(index),
            pipeline: None,
            storage,
        }
    }

    /// Use the application's live coverage and reconciliation pipeline.
    pub(crate) fn for_app(state: &AppState) -> Self {
        Self {
            index: state.index_worker.index().cloned(),
            pipeline: Some(state.pipeline.clone()),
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
        let index = self.index.clone().ok_or(ResearchError::SearchUnavailable)?;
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
        let progress = match &self.pipeline {
            Some(pipeline) => pipeline.get_progress(collection_id).await,
            None => None,
        };
        let (mut coverage, revision) = progress
            .map(|p| (p.search, p.listing_revision))
            .unwrap_or_default();
        if self.index.is_none() {
            coverage.catalog = SearchState::Unavailable;
            coverage.evidence = SearchState::Unavailable;
        }
        (coverage, revision)
    }

    fn index_for(&self, status: SearchState) -> Result<&milli::Index, ResearchError> {
        match status {
            SearchState::Checking => Err(ResearchError::SearchChecking),
            SearchState::Unavailable => Err(ResearchError::SearchUnavailable),
            _ => self
                .index
                .as_deref()
                .ok_or(ResearchError::SearchUnavailable),
        }
    }

    async fn stale_result(&self, collection: NamespaceId, id: &str) {
        if let Some(pipeline) = &self.pipeline {
            pipeline.stale_result(collection, id).await;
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
        let storage = self.storage.read().await;
        let heads = storage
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
            let available = evidence_available(&storage, &head).await?;
            let mut summary = summary_of(&head, available, None);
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
        drop(storage);
        for id in stale {
            self.stale_result(collection, id).await;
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

    /// One document's summary, or `None` when the collection does not record it.
    pub async fn document(
        &self,
        collection: NamespaceId,
        document_id: &str,
    ) -> Result<Option<DocumentSummary>, ResearchError> {
        let collection_id = collection.to_string();
        let coverage = self.search_coverage(&collection_id).await;
        let storage = self.storage.read().await;
        let Some(head) = storage.document_head(collection, document_id).await? else {
            return Ok(None);
        };
        let evidence_available = evidence_available(&storage, &head).await?;
        let partially_indexed = match (
            self.index_for(coverage.evidence),
            searchable_revision(&head),
        ) {
            (Ok(index), Some(revision)) if evidence_available => {
                search::extraction_index_coverage(index, &collection_id, &head.id, revision)?
            }
            _ => None,
        };
        Ok(Some(summary_of(
            &head,
            evidence_available,
            partially_indexed,
        )))
    }

    // =====================================================================
    // Search
    // =====================================================================

    /// Ranked search over one collection's active, ready documents.
    ///
    /// Each hit is re-checked against storage: a document that has been
    /// trashed, whose selection changed, or whose artifact is not local is not
    /// returned.
    pub async fn search(
        &self,
        collection: NamespaceId,
        query: &str,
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
                offset: 0,
                collection_id: &collection_id,
            },
        )?;

        let mut hits = Vec::with_capacity(results.hits.len());
        for hit in results.hits {
            let (head, evidence) = match self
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
                    self.stale_result(collection, &hit.document_id).await;
                    continue;
                }
                Err(error) => return Err(error),
            };
            let record = head
                .record
                .as_ref()
                .expect("a ready document has a membership record");
            if record.name != hit.document_name {
                mark_incomplete(&mut coverage.evidence);
                self.stale_result(collection, &hit.document_id).await;
                continue;
            }
            let revision = hit.result_revision.clone();

            let (start, end, highlight) = match &hit.excerpt {
                Some(excerpt) => (
                    excerpt.start_byte,
                    excerpt.end_byte,
                    Some(excerpt.quote.start_byte..excerpt.quote.end_byte),
                ),
                None => (
                    0,
                    evidence.text.floor_char_boundary(MAX_PASSAGE_BYTES),
                    None,
                ),
            };

            let passage = window(
                &evidence,
                &record.name,
                &collection_id,
                &head.id,
                &revision,
                start,
                end,
                highlight.clone(),
            )?;

            let quote = highlight.map(|range| Citation {
                collection_id: collection_id.clone(),
                document_id: head.id.clone(),
                document_name: record.name.clone(),
                revision: revision.clone(),
                start_byte: range.start,
                end_byte: range.end,
            });

            hits.push(SearchHit {
                document_id: head.id.clone(),
                document_name: record.name.clone(),
                revision,
                score: search::compute_hit_score(&hit.scores),
                partially_indexed: hit.partially_indexed,
                passage,
                quote,
            });
        }

        if snapshot != self.search_snapshot(&collection_id).await {
            mark_incomplete(&mut coverage.evidence);
        }
        Ok(SearchResponse {
            total_hits: results.total_hits,
            hits,
            coverage,
        })
    }

    // =====================================================================
    // Reading
    // =====================================================================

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
        let (head, evidence) = self
            .ready_document(collection, document_id, revision)
            .await?;
        let record = head
            .record
            .as_ref()
            .expect("a ready document always has a membership record");
        let revision = head
            .revision()
            .expect("a ready document always has a revision")
            .to_string();

        let max_bytes = max_bytes.clamp(1, MAX_PASSAGE_BYTES);
        let end = evidence
            .text
            .floor_char_boundary(start_byte.saturating_add(max_bytes));

        window(
            &evidence,
            &record.name,
            &collection.to_string(),
            &head.id,
            &revision,
            start_byte,
            end,
            None,
        )
    }

    /// The selected revision of an active document, for a tool opening a
    /// figure without an explicit revision.
    pub async fn current_revision(
        &self,
        collection: NamespaceId,
        document_id: &str,
    ) -> Result<String, ResearchError> {
        let storage = self.storage.read().await;
        let head = Self::checked_head(&storage, collection, document_id, None).await?;
        Ok(head
            .revision()
            .expect("a ready document has a root")
            .to_string())
    }

    // =====================================================================
    // Desktop reader
    // =====================================================================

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
        let collection_id = collection.to_string();
        let coverage = self.search_coverage(&collection_id).await;
        let storage = self.storage.read().await;
        let (head, revision, root) = if let Some(revision) = revision {
            let (head, root) =
                Self::named_document(&storage, collection, document_id, revision).await?;
            (head, revision.to_string(), root)
        } else {
            let head = Self::checked_head(&storage, collection, document_id, None).await?;
            let revision = head
                .revision()
                .expect("a ready document has a root")
                .to_string();
            let root = revision.parse().map_err(anyhow::Error::from)?;
            (head, revision, root)
        };
        let (mime, evidence) = storage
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
        let current_revision = match &head.result {
            ResultState::Ready { revision, .. } => Some(revision.clone()),
            ResultState::Pending | ResultState::Unknown { .. } => None,
        };
        let partially_indexed = match self.index_for(coverage.evidence) {
            Ok(index) if searchable_revision(&head) == Some(revision.as_str()) => {
                search::extraction_index_coverage(index, &collection_id, document_id, &revision)?
            }
            _ => None,
        };
        Ok(DocumentExtraction {
            document_id: head.id,
            name: head
                .record
                .expect("reader requires a membership record")
                .name,
            revision,
            current_revision,
            mime,
            markdown: evidence.text,
            figures: figure_handles(&evidence.figures),
            diagnostics: evidence.diagnostics,
            partially_indexed,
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
        let storage = self.storage.read().await;
        let (_, root) = Self::named_document(&storage, collection, document_id, revision).await?;
        let figures = storage
            .artifact_figures(collection, document_id, root)
            .await?
            .ok_or_else(|| waiting(document_id))?;
        Self::figure_payload(&storage, document_id, &figures, occurrence).await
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
        let storage = self.storage.read().await;
        let (head, root) = if let Some(revision) = revision {
            let (head, root) =
                Self::named_document(&storage, collection, document_id, revision).await?;
            (head, Some(root))
        } else {
            let head = Self::document_head(&storage, collection, document_id).await?;
            Self::reader_record(&head, false)?;
            (head, None)
        };
        let (len, reader) = storage
            .source_reader(collection, document_id, root)
            .await?
            .ok_or_else(|| waiting(document_id))?;
        Ok(DocumentOriginal {
            name: head
                .record
                .expect("reader requires a membership record")
                .name,
            len,
            reader,
        })
    }

    // =====================================================================
    // Shared resolution
    // =====================================================================

    /// A figure's bytes, checked against the document's current revision.
    pub async fn figure(
        &self,
        collection: NamespaceId,
        document_id: &str,
        revision: &str,
        occurrence: usize,
    ) -> Result<FigurePayload, ResearchError> {
        let storage = self.storage.read().await;
        let head = Self::checked_head(&storage, collection, document_id, Some(revision)).await?;
        let evidence = storage
            .evidence(collection, &head)
            .await?
            .ok_or_else(|| waiting(document_id))?;
        Self::figure_payload(&storage, document_id, &evidence.figures, occurrence).await
    }

    async fn figure_payload(
        storage: &Storage,
        document_id: &str,
        figures: &[FigureRef],
        occurrence: usize,
    ) -> Result<FigurePayload, ResearchError> {
        let Some(figure) = figures.get(occurrence) else {
            return Err(ResearchError::InvalidRange {
                message: format!(
                    "document {document_id} has {} figure(s); occurrence {occurrence} is not one",
                    figures.len()
                ),
            });
        };

        let bytes = storage
            .blob(&figure.blob)
            .await?
            .ok_or_else(|| waiting(document_id))?;
        Ok(FigurePayload {
            mime: figure.mime.clone(),
            bytes,
        })
    }

    async fn document_head(
        storage: &Storage,
        collection: NamespaceId,
        document_id: &str,
    ) -> Result<DocumentHead, ResearchError> {
        storage
            .document_head(collection, document_id)
            .await?
            .ok_or_else(|| ResearchError::NotFound {
                document_id: document_id.to_string(),
            })
    }

    fn reader_record(
        head: &DocumentHead,
        allow_trashed: bool,
    ) -> Result<&DocumentRecord, ResearchError> {
        // A known entry whose membership record has not arrived is waiting,
        // not missing: nothing has said it is trashed.
        let record = head.record.as_ref().ok_or_else(|| waiting(&head.id))?;
        if !allow_trashed && !record.is_active() {
            return Err(ResearchError::NotFound {
                document_id: head.id.clone(),
            });
        }
        Ok(record)
    }

    async fn named_document(
        storage: &Storage,
        collection: NamespaceId,
        document_id: &str,
        revision: &str,
    ) -> Result<(DocumentHead, Hash), ResearchError> {
        let head = storage.document_head(collection, document_id).await?;
        let root = storage
            .cataloged_root(collection, document_id, revision)
            .await?;
        match (head, root) {
            (Some(head), Some(root)) => {
                Self::reader_record(&head, true)?;
                Ok((head, root))
            }
            // The catalog entry can sync before even the membership key.
            (None, Some(_)) => Err(waiting(document_id)),
            (Some(_), None) => Err(ResearchError::ArtifactNotFound {
                document_id: document_id.to_string(),
                revision: revision.to_string(),
            }),
            (None, None) => Err(ResearchError::NotFound {
                document_id: document_id.to_string(),
            }),
        }
    }

    /// Resolve active membership and the current extraction, checking the
    /// caller's revision before any offsets or figure occurrences are used.
    async fn checked_head(
        storage: &Storage,
        collection: NamespaceId,
        document_id: &str,
        revision: Option<&str>,
    ) -> Result<DocumentHead, ResearchError> {
        let head = Self::document_head(storage, collection, document_id).await?;
        Self::reader_record(&head, false)?;

        if let Some(expected) = revision {
            if head.revision() != Some(expected) {
                return Err(ResearchError::StaleRevision {
                    document_id: document_id.to_string(),
                    revision: expected.to_string(),
                });
            }
        }

        match &head.result {
            // The collection knows the document but has no extraction for it:
            // nothing was published, so there is no text to read.
            ResultState::Pending => Err(ResearchError::NotExtracted {
                document_id: document_id.to_string(),
                message: "no extraction has been published for it".to_string(),
            }),
            // The extraction is named but its content has not arrived.
            ResultState::Unknown { .. } => Err(waiting(document_id)),
            ResultState::Ready { .. } => Ok(()),
        }?;

        Ok(head)
    }

    /// Resolve an active document's current evidence.
    async fn ready_document(
        &self,
        collection: NamespaceId,
        document_id: &str,
        revision: Option<&str>,
    ) -> Result<(DocumentHead, Evidence), ResearchError> {
        let storage = self.storage.read().await;
        let head = Self::checked_head(&storage, collection, document_id, revision).await?;
        let evidence = storage
            .evidence(collection, &head)
            .await?
            .ok_or_else(|| waiting(document_id))?;
        Ok((head, evidence))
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

fn figure_handles(figures: &[FigureRef]) -> Vec<FigureHandle> {
    figures
        .iter()
        .enumerate()
        .map(|(occurrence, figure)| FigureHandle {
            occurrence,
            mime: figure.mime.clone(),
        })
        .collect()
}

/// The revision that can qualify for Research, subject to local availability.
fn searchable_revision(head: &DocumentHead) -> Option<&str> {
    match &head.result {
        ResultState::Ready { revision, .. } if head.is_active() => Some(revision),
        _ => None,
    }
}

async fn evidence_available(storage: &Storage, head: &DocumentHead) -> Result<bool> {
    match &head.result {
        ResultState::Ready { revision, .. } if head.record.is_some() => {
            storage.artifact_complete(revision).await
        }
        _ => Ok(false),
    }
}

/// Build one document's listing summary.
///
/// `evidence_available` is whether the selected extraction's whole artifact is
/// complete locally and `partially_indexed` is the current Research coverage. No
/// evidence text and no image bytes are read to build it.
pub(crate) fn summary_of(
    head: &DocumentHead,
    evidence_available: bool,
    partially_indexed: Option<bool>,
) -> DocumentSummary {
    let membership = head
        .record
        .as_ref()
        .map(|record| MembershipView::from(&record.membership));

    let status = match (&head.record, &head.result) {
        // A member whose membership record or extraction has not synced yet,
        // and one with no published extraction at all, show no readable
        // content: the listing says so instead of inventing a blank document.
        (None, _) | (_, ResultState::Pending) | (_, ResultState::Unknown { .. }) => {
            DocumentStatus::WaitingForContent
        }
        (_, ResultState::Ready { mime, .. }) => {
            if evidence_available {
                DocumentStatus::Ready { mime: mime.clone() }
            } else {
                DocumentStatus::WaitingForEvidence
            }
        }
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
        partially_indexed: if evidence_available {
            partially_indexed
        } else {
            None
        },
    }
}

/// Build a passage for the byte window `[start, end)` of `evidence`.
#[allow(clippy::too_many_arguments)]
fn window(
    evidence: &Evidence,
    document_name: &str,
    collection_id: &str,
    document_id: &str,
    revision: &str,
    start: usize,
    end: usize,
    highlight: Option<Range<usize>>,
) -> Result<Passage, ResearchError> {
    let text = &evidence.text;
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
        figures: figure_handles(&evidence.figures),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extraction::Extraction;

    /// A research over one temporary collection holding one ready document
    /// with the given canonical text.
    async fn research_with_document(
        text: &str,
    ) -> (tempfile::TempDir, Research, iroh_docs::NamespaceId, String) {
        research_with_extraction(Extraction {
            parser: Default::default(),
            mime: "text/plain".into(),
            text: text.to_string(),
            figures: Vec::new(),
            diagnostics: Diagnostics::default(),
        })
        .await
    }

    /// A research over one temporary collection holding one ready document
    /// with `extraction`'s evidence.
    async fn research_with_extraction(
        extraction: Extraction,
    ) -> (tempfile::TempDir, Research, iroh_docs::NamespaceId, String) {
        let temp = tempfile::tempdir().unwrap();
        let storage = Arc::new(RwLock::new(
            Storage::open(&temp.path().join("iroh")).await.unwrap(),
        ));
        let index = Arc::new(crate::search::open_index(&temp.path().join("search")).unwrap());
        let (namespace, _) = storage
            .write()
            .await
            .create_collection("Research")
            .await
            .unwrap();

        let path = temp.path().join("note.txt");
        std::fs::write(&path, &extraction.text).unwrap();
        let prepared = storage
            .write()
            .await
            .prepare_import(namespace, &path)
            .await
            .unwrap();
        let document_id = prepared.document_id.clone();
        storage
            .write()
            .await
            .publish_import(namespace, prepared, extraction)
            .await
            .unwrap();

        let research = Research::new(index, storage);
        (temp, research, namespace, document_id)
    }

    /// A document whose membership record has not arrived is waiting for
    /// content, not missing: nothing has said it is trashed.
    #[tokio::test]
    async fn a_document_waiting_for_content_is_not_reported_missing() {
        let temp = tempfile::tempdir().unwrap();
        let storage = Arc::new(RwLock::new(
            Storage::open(&temp.path().join("iroh")).await.unwrap(),
        ));
        let index = Arc::new(crate::search::open_index(&temp.path().join("search")).unwrap());
        let (namespace, _) = storage
            .write()
            .await
            .create_collection("Arriving")
            .await
            .unwrap();

        let document_id = iroh_blobs::Hash::new(b"document whose record is arriving").to_hex();
        {
            let storage = storage.write().await;
            let doc = storage.docs().open(namespace).await.unwrap().unwrap();
            doc.set_hash(
                storage.author_id(),
                crate::storage::doc_key(&document_id).into_bytes(),
                iroh_blobs::Hash::new(b"membership record not yet downloaded"),
                32,
            )
            .await
            .unwrap();
            doc.close().await.unwrap();
        }

        let research = Research::new(index, storage);
        let error = research
            .read(namespace, &document_id, None, 0, 100)
            .await
            .unwrap_err();
        assert!(
            matches!(error, ResearchError::WaitingForContent { .. }),
            "{error}"
        );
        let error = research
            .figure(namespace, &document_id, "any-revision", 0)
            .await
            .unwrap_err();
        assert!(
            matches!(error, ResearchError::WaitingForContent { .. }),
            "{error}"
        );

        let summary = research
            .document(namespace, &document_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(summary.status, DocumentStatus::WaitingForContent);
        assert!(research
            .search(namespace, "anything", 10)
            .await
            .unwrap()
            .hits
            .is_empty());
    }

    #[tokio::test]
    async fn stored_content_is_readable_without_a_search_index() {
        let (_temp, mut research, namespace, document_id) =
            research_with_document("some stored text").await;
        research.index = None;

        let summary = research
            .document(namespace, &document_id)
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(summary.status, DocumentStatus::Ready { .. }));
        assert_eq!(summary.partially_indexed, None);
        let extraction = research
            .extraction(namespace, &document_id, None, &[])
            .await
            .unwrap();
        assert_eq!(extraction.markdown, "some stored text");
        assert_eq!(extraction.partially_indexed, None);
        let passage = research
            .read(namespace, &document_id, None, 0, 100)
            .await
            .unwrap();
        assert_eq!(passage.text(), extraction.markdown);

        assert!(matches!(
            research.search(namespace, "text", 10).await,
            Err(ResearchError::SearchUnavailable)
        ));
        assert!(matches!(
            research.documents(namespace, 10).await,
            Err(ResearchError::SearchUnavailable)
        ));
    }

    /// A trashed document is not served by scoped tool reads.
    #[tokio::test]
    async fn trashed_documents_are_not_read() {
        let (_temp, research, namespace, document_id) =
            research_with_document("some searchable text").await;
        let revision = research
            .current_revision(namespace, &document_id)
            .await
            .unwrap();

        research
            .storage
            .read()
            .await
            .trash_document(namespace, &document_id)
            .await
            .unwrap();

        assert!(matches!(
            research
                .read(namespace, &document_id, None, 0, 100)
                .await
                .unwrap_err(),
            ResearchError::NotFound { .. }
        ));
        assert!(matches!(
            research
                .figure(namespace, &document_id, &revision, 0)
                .await
                .unwrap_err(),
            ResearchError::NotFound { .. }
        ));
        assert!(research
            .search(namespace, "searchable", 10)
            .await
            .unwrap()
            .hits
            .is_empty());
    }
}
