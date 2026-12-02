//! Scoped research operations: list, search, read, find and figures.
//!
//! The chat tools and the desktop reader are the same operations: everything
//! here takes a collection, checks the document's current membership and
//! revision when it serves a passage, and returns app-owned display strings
//! with UTF-8 byte citations. Offsets are bytes of one document's evidence
//! revision; text is sliced in Rust, so no client ever uses a byte offset as a
//! character or UTF-16 index.
//!
//! The search index is only a way to find documents. Every quote, passage and
//! figure is served from storage against the revision the hit was indexed
//! from, so a stale index cannot disclose a trashed document and a citation
//! from older evidence is explicitly unavailable instead of being applied to
//! another text.

use std::ops::Range;
use std::sync::Arc;

use anyhow::Result;
use iroh_docs::NamespaceId;
use serde::{Deserialize, Serialize};
use tokio::sync::RwLock;

use crate::extraction::{Diagnostics, FailureKind, Location, UnitKind, UnitSet};
use crate::search::{self, SearchParams};
use crate::storage::{DocumentHead, DocumentHeadPage, Evidence, Membership, ResultState, Storage};

/// The collection, document, revision and byte range one passage came from.
///
/// The revision is the content hash of the `result/<document>` record that
/// named the evidence text, so a citation is only ever resolved against the
/// exact bytes it was taken from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Citation {
    /// The collection the document belongs to.
    pub collection_id: String,
    /// The document's original hash.
    pub document_id: String,
    /// The document's filename at the time it was read.
    pub document_name: String,
    /// The evidence revision the offsets belong to.
    pub revision: String,
    /// Start byte of the cited text (inclusive).
    pub start_byte: usize,
    /// End byte of the cited text (exclusive).
    pub end_byte: usize,
}

/// One unit whose extractor-reported range overlaps a passage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnitLabel {
    /// The 1-based page, slide or sheet number.
    pub number: u32,
    /// The sheet's display name, when the extractor supplied one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sheet: Option<String>,
}

/// A run of displayed text, marked when it is the cited part of a passage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextSegment {
    /// The text to display.
    pub text: String,
    /// Whether this run is the cited text.
    pub highlight: bool,
}

/// A figure of the current revision, addressed by occurrence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FigureHandle {
    /// The figure's occurrence index within the document's evidence.
    pub occurrence: usize,
    /// The figure's media type.
    pub mime: String,
    /// The 1-based unit it appears on; `None` for a document-level figure.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<u32>,
}

/// A bounded passage of one document, with everything needed to show it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Passage {
    /// Where exactly this passage came from.
    pub citation: Citation,
    /// The passage's text, split at the cited range.
    pub segments: Vec<TextSegment>,
    /// What the document's units are, when it is paginated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit_kind: Option<UnitKind>,
    /// The units that cover the passage, in unit order.
    pub labels: Vec<UnitLabel>,
    /// Total evidence text length in bytes.
    pub total_bytes: usize,
    /// Whether text exists before the passage.
    pub has_more_before: bool,
    /// Whether text exists after the passage.
    pub has_more_after: bool,
    /// Figures on the units the passage covers, and document-level figures.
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
    /// The 1-based unit it appears on; `None` for a document-level figure.
    pub unit: Option<u32>,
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
    /// membership record, or the evidence of a published result, or — for a
    /// member with no result at all — its original.
    WaitingForContent,
    /// The document is an accepted original with no extraction result yet.
    Pending,
    /// The document is extracted, but its evidence bytes have not arrived.
    WaitingForEvidence,
    /// The document's extraction is published.
    Ready {
        /// The MIME type the extractor detected for the original.
        mime: String,
        /// The document's units, when it is paginated.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        units: Option<UnitSet>,
    },
    /// The document's bytes could not be extracted.
    Failed {
        /// Why the input could not be extracted.
        kind: FailureKind,
        /// The extractor's message.
        message: String,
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
    /// `None` while it has no index record.
    pub partially_indexed: Option<bool>,
}

impl DocumentSummary {
    /// Whether this document is an active member.
    pub fn is_active(&self) -> bool {
        matches!(self.membership, Some(MembershipView::Active))
    }
}

/// One page of a collection's document listing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentPage {
    /// Documents matching the listing's filter, before pagination.
    pub total: usize,
    /// The requested page.
    pub documents: Vec<DocumentSummary>,
}

/// A document's reader projection: everything except its text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentOutline {
    /// The document this outline describes.
    pub document_id: String,
    /// The filename.
    pub name: String,
    /// The revision citations must name.
    pub revision: String,
    /// The MIME type the extractor detected for the original.
    pub mime: String,
    /// The document's units, when it is paginated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub units: Option<UnitSet>,
    /// The units that kept a text range.
    pub locations: Vec<Location>,
    /// Figures in document order, one per occurrence.
    pub figures: Vec<FigureHandle>,
    /// How the text was produced and what could not be read.
    pub diagnostics: Diagnostics,
    /// Total evidence text length in bytes.
    pub text_bytes: usize,
    /// Whether search coverage is partial for this document.
    pub partially_indexed: Option<bool>,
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
    /// Total hits before the limit.
    pub total_hits: usize,
    /// The returned hits.
    pub hits: Vec<SearchHit>,
}

/// Why a scoped read could not be served.
#[derive(Debug, thiserror::Error)]
pub enum ResearchError {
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

    /// The requested byte range cannot be sliced out of the evidence.
    #[error("{message}")]
    InvalidRange {
        /// What is wrong with the range.
        message: String,
    },

    /// A figure is larger than one response may carry.
    #[error(
        "figure {document_id}'s image is {len} bytes, larger than the {limit}-byte figure limit"
    )]
    FigureTooLarge {
        /// The document whose figure was asked for.
        document_id: String,
        /// The figure's complete size in bytes.
        len: u64,
        /// The largest figure this operation serves.
        limit: u64,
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
            | Self::FigureTooLarge { document_id, .. } => Some(document_id),
            Self::InvalidRange { .. } | Self::Storage(_) => None,
        }
    }
}

/// The scoped operations, over one search index and one storage.
#[derive(Clone)]
pub struct Research {
    /// The local search index.
    pub index: Arc<milli::Index>,
    /// The collection storage.
    pub storage: Arc<RwLock<Storage>>,
}

/// Largest window a single read returns.
pub const MAX_PASSAGE_BYTES: usize = 32 * 1024;

/// Largest context a citation or a literal find adds on either side of the
/// cited text. A caller asking for more is clamped: one conversation turn never
/// carries an unbounded slice of a document.
pub const MAX_CONTEXT_BYTES: usize = 4 * 1024;

/// Largest number of literal occurrences one find returns.
pub const MAX_FIND_MATCHES: usize = 100;

/// Largest number of ranked hits one search returns.
pub const MAX_SEARCH_HITS: usize = 50;

/// Largest figure one operation materializes.
///
/// The bound is applied to the figure blob's complete size, before its bytes
/// are read: an over-large image is refused with
/// [`ResearchError::FigureTooLarge`] instead of being loaded and then
/// rejected, so neither the chat tool nor the desktop boundary can be made to
/// allocate an arbitrary image.
pub const MAX_FIGURE_BYTES: u64 = 64 * 1024 * 1024;

impl Research {
    /// Build the operations over a search index and storage.
    pub fn new(index: Arc<milli::Index>, storage: Arc<RwLock<Storage>>) -> Self {
        Self { index, storage }
    }

    // =====================================================================
    // Listing
    // =====================================================================

    /// One page of a collection's documents, sorted by name.
    ///
    /// The page is built from the collection's lightweight entries: membership
    /// records for ordering and one result entry per listed document. No
    /// evidence text and no image bytes are read, and index coverage is read
    /// for the returned page in one transaction.
    ///
    /// A document whose membership record has not synced yet is listed as
    /// waiting for content: its entry is durable, so the collection knows the
    /// document, and hiding it would make a known document disappear.
    pub async fn documents(
        &self,
        collection: NamespaceId,
        include_trashed: bool,
        offset: usize,
        limit: usize,
    ) -> Result<DocumentPage, ResearchError> {
        let collection_id = collection.to_string();
        let DocumentHeadPage { total, heads } = {
            let storage = self.storage.read().await;
            storage
                .document_page(collection, include_trashed, offset, limit)
                .await?
        };

        let indexed = search::partially_indexed_documents(
            &self.index,
            &collection_id,
            heads.iter().map(|head| head.id.as_str()),
        )?;

        let mut documents = Vec::with_capacity(heads.len());
        {
            let storage = self.storage.read().await;
            for head in heads {
                let evidence_available = match head.evidence() {
                    Some(evidence) => storage.blob_available(evidence).await?,
                    None => false,
                };
                let original_available = match head.result {
                    ResultState::Pending => storage.blob_available(&head.id).await?,
                    _ => false,
                };
                documents.push(summary_of(
                    &head,
                    evidence_available,
                    original_available,
                    indexed.get(&head.id).copied(),
                ));
            }
        }

        Ok(DocumentPage { total, documents })
    }

    /// One document's summary, or `None` when the collection does not record it.
    pub async fn document(
        &self,
        collection: NamespaceId,
        document_id: &str,
    ) -> Result<Option<DocumentSummary>, ResearchError> {
        let head = {
            let storage = self.storage.read().await;
            storage.document_head(collection, document_id).await?
        };
        let Some(head) = head else {
            return Ok(None);
        };

        let collection_id = collection.to_string();
        let (evidence_available, original_available) = {
            let storage = self.storage.read().await;
            let evidence_available = match head.evidence() {
                Some(evidence) => storage.blob_available(evidence).await?,
                None => false,
            };
            let original_available = match head.result {
                ResultState::Pending => storage.blob_available(&head.id).await?,
                _ => false,
            };
            (evidence_available, original_available)
        };
        let partially_indexed =
            search::is_partially_indexed(&self.index, &collection_id, &head.id)?;
        Ok(Some(summary_of(
            &head,
            evidence_available,
            original_available,
            partially_indexed,
        )))
    }

    // =====================================================================
    // Search
    // =====================================================================

    /// Ranked search over one collection's active, ready documents.
    ///
    /// Each hit is re-checked against storage: a document that has been
    /// trashed, re-extracted or whose evidence is not local is not returned.
    pub async fn search(
        &self,
        collection: NamespaceId,
        query: &str,
        limit: usize,
    ) -> Result<SearchResponse, ResearchError> {
        let collection_id = collection.to_string();
        let results = search::search_index(
            &self.index,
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
                // A stale or hidden document is not disclosed; a storage
                // failure is not a verdict about the query.
                Err(
                    ResearchError::NotFound { .. }
                    | ResearchError::NotExtracted { .. }
                    | ResearchError::WaitingForContent { .. }
                    | ResearchError::StaleRevision { .. },
                ) => continue,
                Err(error) => return Err(error),
            };
            let Some(record) = head.record.as_ref() else {
                continue;
            };
            let revision = hit.result_revision.clone();

            let (start, end, highlight) = match &hit.excerpt {
                Some(excerpt) => (
                    excerpt.start_byte,
                    excerpt.end_byte,
                    Some(excerpt.quote.start_byte..excerpt.quote.end_byte),
                ),
                None => (0, MAX_PASSAGE_BYTES.min(evidence.text.len()), None),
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

        Ok(SearchResponse {
            total_hits: results.total_hits,
            hits,
        })
    }

    // =====================================================================
    // Reading
    // =====================================================================

    /// Read a bounded window of a document's current evidence.
    ///
    /// `revision` is checked when the caller has one: a citation from other
    /// evidence is [`ResearchError::StaleRevision`], never silently applied to
    /// this text.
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
        if start_byte > evidence.text.len() {
            return Err(ResearchError::InvalidRange {
                message: format!(
                    "offset {start_byte} is past the end of the {} -byte text",
                    evidence.text.len()
                ),
            });
        }
        let end = floor_boundary(&evidence.text, start_byte.saturating_add(max_bytes));
        whole_range(&evidence.text, &(start_byte..end))?;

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

    /// Open a citation: the cited bytes with bounded context around them.
    ///
    /// The citation's revision and the document's membership are checked when
    /// the passage is served, so a citation from older evidence, or from a
    /// document that has since been trashed, is explicitly unavailable.
    pub async fn citation(
        &self,
        collection: NamespaceId,
        citation: &Citation,
        context_bytes: usize,
    ) -> Result<Passage, ResearchError> {
        if citation.collection_id != collection.to_string() {
            return Err(ResearchError::NotFound {
                document_id: citation.document_id.clone(),
            });
        }
        let (head, evidence) = self
            .ready_document(collection, &citation.document_id, Some(&citation.revision))
            .await?;
        let record = head
            .record
            .as_ref()
            .expect("a ready document always has a membership record");
        let cited = citation.start_byte..citation.end_byte;
        let span = context_window(&evidence.text, cited.clone(), context_bytes)?;

        window(
            &evidence,
            &record.name,
            &citation.collection_id,
            &head.id,
            &citation.revision,
            span.start,
            span.end,
            Some(cited),
        )
    }

    /// Every literal occurrence of `query` in a document's complete evidence.
    ///
    /// The find runs over the whole stored text, not the search index, so text
    /// beyond milli's per-field coverage is found too. Matching is
    /// case-insensitive and literal: query syntax is never interpreted. An
    /// occurrence larger than one passage is refused rather than returned as an
    /// unbounded slice of the document.
    pub async fn find(
        &self,
        collection: NamespaceId,
        document_id: &str,
        query: &str,
        limit: usize,
        context_bytes: usize,
    ) -> Result<Vec<Passage>, ResearchError> {
        let (head, evidence) = self.ready_document(collection, document_id, None).await?;
        let record = head
            .record
            .as_ref()
            .expect("a ready document always has a membership record");
        let revision = head
            .revision()
            .expect("a ready document always has a revision")
            .to_string();
        let collection_id = collection.to_string();

        let mut passages = Vec::new();
        for range in literal_matches(&evidence.text, query, limit.min(MAX_FIND_MATCHES)) {
            let span = context_window(&evidence.text, range.clone(), context_bytes)?;
            passages.push(window(
                &evidence,
                &record.name,
                &collection_id,
                &head.id,
                &revision,
                span.start,
                span.end,
                Some(range),
            )?);
        }
        Ok(passages)
    }

    // =====================================================================
    // Outline and figures
    // =====================================================================

    /// A document's reader projection, without its text.
    pub async fn outline(
        &self,
        collection: NamespaceId,
        document_id: &str,
    ) -> Result<DocumentOutline, ResearchError> {
        let (head, evidence) = self.ready_document(collection, document_id, None).await?;
        let record = head
            .record
            .as_ref()
            .expect("a ready document always has a membership record");
        let revision = head
            .revision()
            .expect("a ready document always has a revision")
            .to_string();
        let mime = match &head.result {
            ResultState::Ready { mime, .. } => mime.clone(),
            _ => String::new(),
        };
        let partially_indexed =
            search::is_partially_indexed(&self.index, &collection.to_string(), &head.id)?;

        Ok(DocumentOutline {
            document_id: head.id.clone(),
            name: record.name.clone(),
            revision,
            mime,
            units: evidence.units,
            locations: evidence.locations.clone(),
            figures: evidence
                .figures
                .iter()
                .enumerate()
                .map(|(occurrence, figure)| FigureHandle {
                    occurrence,
                    mime: figure.mime.clone(),
                    unit: figure.unit,
                })
                .collect(),
            diagnostics: evidence.diagnostics.clone(),
            text_bytes: evidence.text.len(),
            partially_indexed,
        })
    }

    /// A figure's bytes, checked against the document's current revision.
    ///
    /// The figure is addressed by document, revision and occurrence: the
    /// occurrence is resolved against the current evidence, and the image is
    /// bounded by [`MAX_FIGURE_BYTES`] from the blob store's own size *before*
    /// its bytes are read. An image that is still downloading, one that is
    /// larger than the bound, an occurrence the evidence does not have and a
    /// revision that is no longer current are four different answers; a
    /// storage failure is never turned into any of them.
    pub async fn figure(
        &self,
        collection: NamespaceId,
        document_id: &str,
        revision: &str,
        occurrence: usize,
    ) -> Result<FigurePayload, ResearchError> {
        let storage = self.storage.read().await;
        let head = Self::checked_head(&storage, collection, document_id, Some(revision)).await?;
        let evidence = storage.evidence(collection, &head).await?.ok_or_else(|| {
            ResearchError::WaitingForContent {
                document_id: document_id.to_string(),
            }
        })?;

        let Some(figure) = evidence.figures.get(occurrence) else {
            return Err(ResearchError::InvalidRange {
                message: format!(
                    "document {document_id} has {} figure(s); occurrence {occurrence} is not one",
                    evidence.figures.len()
                ),
            });
        };

        match storage.blob_len(&figure.blob).await? {
            // The evidence names this image, so the figure exists at this
            // occurrence; its bytes are simply not here yet.
            None => Err(ResearchError::WaitingForContent {
                document_id: document_id.to_string(),
            }),
            Some(len) if len > MAX_FIGURE_BYTES => Err(ResearchError::FigureTooLarge {
                document_id: document_id.to_string(),
                len,
                limit: MAX_FIGURE_BYTES,
            }),
            Some(_) => {
                let bytes = storage.blob(&figure.blob).await?.ok_or_else(|| {
                    ResearchError::WaitingForContent {
                        document_id: document_id.to_string(),
                    }
                })?;
                Ok(FigurePayload {
                    mime: figure.mime.clone(),
                    unit: figure.unit,
                    bytes,
                })
            }
        }
    }

    // =====================================================================
    // Shared resolution
    // =====================================================================

    /// Resolve an active document's current head, optionally checking that the
    /// caller is reading the revision it thinks it is.
    ///
    /// This is the one place membership, result state and current revision are
    /// decided: every scoped read — the passage reads, the find, the outline
    /// and the figure read — goes through it, so they answer a trashed
    /// document, a member still downloading, an unpublished extraction and a
    /// stale citation the same way. It reads no evidence, so a caller that does
    /// not need the text (the figure read resolves one occurrence first) does
    /// not parse it twice.
    async fn checked_head(
        storage: &Storage,
        collection: NamespaceId,
        document_id: &str,
        revision: Option<&str>,
    ) -> Result<DocumentHead, ResearchError> {
        let head = storage
            .document_head(collection, document_id)
            .await?
            .ok_or_else(|| ResearchError::NotFound {
                document_id: document_id.to_string(),
            })?;

        // A known entry whose membership record has not arrived is waiting for
        // content, not missing: nothing has said it is trashed.
        if head.record.is_none() {
            return Err(ResearchError::WaitingForContent {
                document_id: document_id.to_string(),
            });
        }
        if !head.is_active() {
            return Err(ResearchError::NotFound {
                document_id: document_id.to_string(),
            });
        }

        match &head.result {
            ResultState::Pending => {
                // A member whose original has not finished downloading has no
                // work to report: nothing can be said about its extraction
                // until those bytes are here.
                if storage.blob_len(&head.id).await?.is_none() {
                    return Err(ResearchError::WaitingForContent {
                        document_id: document_id.to_string(),
                    });
                }
                return Err(ResearchError::NotExtracted {
                    document_id: document_id.to_string(),
                    message: "no extraction result yet".to_string(),
                });
            }
            ResultState::Unknown { .. } => {
                return Err(ResearchError::WaitingForContent {
                    document_id: document_id.to_string(),
                })
            }
            ResultState::Failed { kind, message, .. } => {
                return Err(ResearchError::NotExtracted {
                    document_id: document_id.to_string(),
                    message: format!("extraction failed ({}): {message}", kind.label()),
                })
            }
            ResultState::Ready { .. } => {}
        }

        if let Some(expected) = revision {
            let current = head
                .revision()
                .expect("a ready result record names its evidence revision");
            if expected != current {
                return Err(ResearchError::StaleRevision {
                    document_id: document_id.to_string(),
                    revision: expected.to_string(),
                });
            }
        }

        Ok(head)
    }

    /// Resolve an active document's current evidence, optionally checking that
    /// the caller is reading the revision it thinks it is.
    async fn ready_document(
        &self,
        collection: NamespaceId,
        document_id: &str,
        revision: Option<&str>,
    ) -> Result<(DocumentHead, Evidence), ResearchError> {
        let storage = self.storage.read().await;
        let head = Self::checked_head(&storage, collection, document_id, revision).await?;
        let evidence = storage.evidence(collection, &head).await?.ok_or_else(|| {
            ResearchError::WaitingForContent {
                document_id: document_id.to_string(),
            }
        })?;
        Ok((head, evidence))
    }
}

/// Build one document's listing summary.
///
/// `evidence_available` is whether the evidence blob is complete locally,
/// `original_available` is whether the original of a document with no result
/// yet is complete locally, and `partially_indexed` is whether the document has
/// an index record with partial coverage (`None` when it has no index record).
/// No evidence text and no image bytes are read to build it.
fn summary_of(
    head: &DocumentHead,
    evidence_available: bool,
    original_available: bool,
    partially_indexed: Option<bool>,
) -> DocumentSummary {
    let membership = head
        .record
        .as_ref()
        .map(|record| MembershipView::from(&record.membership));

    let status = match (&head.record, &head.result) {
        (None, _) | (_, ResultState::Unknown { .. }) => DocumentStatus::WaitingForContent,
        // An accepted member whose original has not finished downloading has
        // nothing to report about its extraction yet: that is waiting for
        // content, not an empty result. Only a local original is pending work.
        (_, ResultState::Pending) if !original_available => DocumentStatus::WaitingForContent,
        (_, ResultState::Pending) => DocumentStatus::Pending,
        (_, ResultState::Ready { mime, units, .. }) => {
            if evidence_available {
                DocumentStatus::Ready {
                    mime: mime.clone(),
                    units: *units,
                }
            } else {
                DocumentStatus::WaitingForEvidence
            }
        }
        (_, ResultState::Failed { kind, message, .. }) => DocumentStatus::Failed {
            kind: *kind,
            message: message.clone(),
        },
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
        partially_indexed,
    }
}

/// The byte window one passage keeps around `quoted`, with `context` bytes on
/// either side, clamped to [`MAX_CONTEXT_BYTES`] and [`MAX_PASSAGE_BYTES`].
///
/// The window always contains the quoted range, and both of its ends are
/// character boundaries of `text`.
fn context_window(
    text: &str,
    quoted: Range<usize>,
    context: usize,
) -> Result<Range<usize>, ResearchError> {
    whole_range(text, &quoted)?;

    let context = context.min(MAX_CONTEXT_BYTES);
    let mut start = floor_boundary(text, quoted.start.saturating_sub(context));
    let mut end = floor_boundary(text, quoted.end.saturating_add(context));

    // The quoted text itself comes first: a window that would exceed
    // MAX_PASSAGE_BYTES gives up its context, trailing before leading, rather
    // than cutting the bytes the caller asked about.
    if end.saturating_sub(start) > MAX_PASSAGE_BYTES {
        end = quoted.end;
        if end.saturating_sub(start) > MAX_PASSAGE_BYTES {
            start = quoted.start;
        }
    }
    Ok(start..end.max(start))
}

/// Check that `range` is a whole range of `text`: in order, inside it, and
/// starting and ending between characters.
///
/// A range that starts or ends inside one character is refused, not snapped to
/// the nearest characters: serving it would cite bytes the caller did not name.
fn whole_range(text: &str, range: &Range<usize>) -> Result<(), ResearchError> {
    if range.start > range.end || range.end > text.len() {
        return Err(ResearchError::InvalidRange {
            message: format!(
                "bytes {}..{} are not a range of the {}-byte text",
                range.start,
                range.end,
                text.len()
            ),
        });
    }
    if !text.is_char_boundary(range.start) || !text.is_char_boundary(range.end) {
        return Err(ResearchError::InvalidRange {
            message: format!(
                "bytes {}..{} are not on UTF-8 character boundaries of the {}-byte text",
                range.start,
                range.end,
                text.len()
            ),
        });
    }
    if range.len() > MAX_PASSAGE_BYTES {
        return Err(ResearchError::InvalidRange {
            message: format!(
                "bytes {}..{} are {} bytes, larger than the {MAX_PASSAGE_BYTES}-byte maximum passage",
                range.start,
                range.end,
                range.len()
            ),
        });
    }
    Ok(())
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
                "bytes {start}..{end} are not a range of the {} -byte text",
                text.len()
            ),
        });
    }

    let highlight = highlight.map(|range| {
        let highlight_start = range.start.clamp(start, end);
        let highlight_end = range.end.clamp(highlight_start, end);
        (
            floor_boundary(text, highlight_start),
            ceil_boundary(text, highlight_end),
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

    let covered = start..end;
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
        unit_kind: evidence.units.map(|units| units.kind),
        labels: labels_in(evidence, covered.clone(), highlight),
        total_bytes: text.len(),
        has_more_before: start > 0,
        has_more_after: end < text.len(),
        figures: figures_in(evidence, covered, highlight),
    })
}

/// The units whose extractor-reported ranges cover the passage or its cited
/// text.
///
/// A label is only derived from a range that actually overlaps: an unmapped
/// passage keeps an empty label list and is still citable by document and
/// excerpt.
fn labels_in(
    evidence: &Evidence,
    covered: Range<usize>,
    highlight: Option<(usize, usize)>,
) -> Vec<UnitLabel> {
    let cited = highlight.map(|(start, end)| start..end);
    evidence
        .locations
        .iter()
        .filter(|location| overlaps(&location.byte_range(), &covered))
        .filter(|location| match &cited {
            Some(cited) => overlaps(&location.byte_range(), cited),
            None => true,
        })
        .map(|location| UnitLabel {
            number: location.number,
            sheet: location.sheet.clone(),
        })
        .collect()
}

/// Whether two half-open byte ranges intersect. An empty range covers nothing.
fn overlaps(a: &Range<usize>, b: &Range<usize>) -> bool {
    a.start < a.end && b.start < b.end && a.start < b.end && b.start < a.end
}

/// The figures on the units the passage covers, and the document-level ones.
fn figures_in(
    evidence: &Evidence,
    covered: Range<usize>,
    highlight: Option<(usize, usize)>,
) -> Vec<FigureHandle> {
    let cited = highlight.map(|(start, end)| start..end);
    let units: Vec<u32> = evidence
        .locations
        .iter()
        .filter(|location| overlaps(&location.byte_range(), &covered))
        .filter(|location| match &cited {
            Some(cited) => overlaps(&location.byte_range(), cited),
            None => true,
        })
        .map(|location| location.number)
        .collect();

    evidence
        .figures
        .iter()
        .enumerate()
        .filter(|(_, figure)| match figure.unit {
            None => true,
            Some(unit) => units.contains(&unit),
        })
        .map(|(occurrence, figure)| FigureHandle {
            occurrence,
            mime: figure.mime.clone(),
            unit: figure.unit,
        })
        .collect()
}

/// The largest char boundary at or below `index`.
fn floor_boundary(text: &str, index: usize) -> usize {
    let mut index = index.min(text.len());
    while index > 0 && !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

/// The smallest char boundary at or above `index`.
fn ceil_boundary(text: &str, index: usize) -> usize {
    let mut index = index.min(text.len());
    while index < text.len() && !text.is_char_boundary(index) {
        index += 1;
    }
    index
}

/// Every case-insensitive literal occurrence of `needle` in `haystack`, as
/// UTF-8 byte ranges. Occurrences do not overlap.
///
/// Matching is literal: no query syntax is interpreted, and text is folded one
/// character at a time, so `ß` does not match `ss`. A match must also begin and
/// end between characters of `haystack`: one character's lowercase can be
/// several characters (`İ` folds to `i` plus a combining dot), and a query that
/// covers only part of such an expansion is no match at all rather than a range
/// that starts or ends inside a character.
pub fn literal_matches(haystack: &str, needle: &str, limit: usize) -> Vec<Range<usize>> {
    let needle_folded = fold(needle);
    if limit == 0 || needle_folded.is_empty() {
        return Vec::new();
    }
    let folded = fold(haystack);

    let mut matches = Vec::new();
    let mut cursor = FoldedCursor::new(haystack);
    for (offset, _) in folded.match_indices(&needle_folded) {
        let (Some(start), Some(end)) = (
            cursor.original_offset(offset),
            cursor.original_offset(offset + needle_folded.len()),
        ) else {
            continue;
        };
        matches.push(start..end);
        if matches.len() == limit {
            break;
        }
    }
    matches
}

/// Fold one character for case-insensitive comparison.
///
/// This is simple per-character lowercasing with the Greek final sigma folded
/// to the medial form, so both spellings of a word match. It is deliberately
/// not full Unicode case folding (`ß` does not fold to `ss`), because one
/// original character then corresponds to a known span of the folded text and
/// that is what keeps [`literal_matches`] offsets whole.
fn fold_char(character: char) -> impl Iterator<Item = char> {
    character.to_lowercase().map(|folded| {
        if folded == '\u{3c2}' {
            '\u{3c3}'
        } else {
            folded
        }
    })
}

/// The byte length one character occupies in the folded text.
fn folded_len(character: char) -> usize {
    fold_char(character).map(char::len_utf8).sum()
}

/// Lowercase `text` one character at a time.
///
/// `str::to_lowercase` applies context rules (Greek final sigma depends on the
/// word's position) that differ from per-character folding, which would
/// desynchronize the folded text from the original character boundaries
/// [`FoldedCursor`] walks.
fn fold(text: &str) -> String {
    text.chars().flat_map(fold_char).collect()
}

/// Maps byte offsets of the folded text back to byte offsets of the original.
///
/// Each original character folds to a known span, so a folded offset maps back
/// only when it falls between two characters — at a span boundary. An offset
/// inside a span is part of one character's lowercase expansion and maps to
/// nothing, which is how [`literal_matches`] refuses to report half a
/// character as a match. Offsets are asked for in ascending order, as
/// `str::match_indices` yields them, so one forward pass answers all of them.
struct FoldedCursor<'a> {
    /// The text being folded.
    text: &'a str,
    /// Byte offset of the next character not yet folded.
    original: usize,
    /// Folded byte offset of `original`.
    folded: usize,
}

impl<'a> FoldedCursor<'a> {
    fn new(text: &'a str) -> Self {
        Self {
            text,
            original: 0,
            folded: 0,
        }
    }

    /// The original byte offset `wanted` falls on, when it falls between two
    /// characters rather than inside one character's folded span.
    fn original_offset(&mut self, wanted: usize) -> Option<usize> {
        while self.folded < wanted {
            let character = self.text[self.original..].chars().next()?;
            self.folded += folded_len(character);
            self.original += character.len_utf8();
        }
        (self.folded == wanted).then_some(self.original)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every passage a literal find returns, quoted.
    async fn found_quotes(text: &str, query: &str, limit: usize) -> Vec<String> {
        let (_temp, research, namespace, document_id) = research_with_document(text).await;
        research
            .find(namespace, &document_id, query, limit, 0)
            .await
            .unwrap()
            .iter()
            .map(Passage::quote)
            .collect()
    }

    /// The byte offset of a passage's highlighted run within its document.
    fn highlight_start(passage: &Passage) -> usize {
        passage.citation.start_byte
            + passage
                .segments
                .iter()
                .take_while(|segment| !segment.highlight)
                .map(|segment| segment.text.len())
                .sum::<usize>()
    }

    /// A literal find is case-insensitive, quotes the stored bytes, and reports
    /// UTF-8 byte offsets of the document rather than characters.
    #[tokio::test]
    async fn find_is_literal_case_insensitive_and_byte_exact() {
        let text = "Préface: the Café agrees. Another CAFÉ.";
        assert_eq!(found_quotes(text, "café", 10).await, vec!["Café", "CAFÉ"]);
        assert_eq!(found_quotes(text, "PRÉFACE", 10).await, vec!["Préface"]);

        let text = "東京の報告書にはneedleが含まれる";
        let (_temp, research, namespace, document_id) = research_with_document(text).await;
        let found = research
            .find(namespace, &document_id, "NEEDLE", 10, 0)
            .await
            .unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].quote(), "needle");
        let start = highlight_start(&found[0]);
        assert_eq!(start, text.find("needle").unwrap());
        assert_ne!(start, text[..start].chars().count());

        // Query syntax is never interpreted, and an empty or absent query finds
        // nothing; a limit bounds how many occurrences come back.
        let text = "a needle (needle) \"needle\"";
        assert_eq!(
            found_quotes(text, "\"needle\"", 10).await,
            vec!["\"needle\""]
        );
        assert!(found_quotes("needle needle needle", "", 10)
            .await
            .is_empty());
        assert!(found_quotes("needle needle needle", "absent", 10)
            .await
            .is_empty());
        assert_eq!(
            found_quotes("needle needle needle", "NEEDLE", 2)
                .await
                .len(),
            2
        );
    }

    /// One character's lowercase can be several characters. A match covers
    /// whole characters of the document or it is no match: a query that covers
    /// only part of one is not reported against it.
    #[tokio::test]
    async fn find_matches_whole_characters_of_the_folded_text() {
        // 'İ' (U+0130) lowercases to "i" plus a combining dot.
        let text = "aİb";
        assert_eq!(found_quotes(text, "i\u{307}", 10).await, vec!["İ"]);
        assert!(
            found_quotes(text, "i", 10).await.is_empty(),
            "half of one character's lowercase is not a match"
        );

        // 'ẞ' (U+1E9E) lowercases to 'ß': three bytes become two.
        assert_eq!(found_quotes("Straße", "ẞ", 10).await, vec!["ß"]);
        assert_eq!(found_quotes("ẞ", "ẞ", 10).await, vec!["ẞ"]);

        // The Greek final sigma is folded to the medial one, so either spelling
        // finds the other, and the quoted bytes stay the stored ones.
        assert_eq!(found_quotes("ΟΔΟΣ", "οδος", 10).await, vec!["ΟΔΟΣ"]);
        assert_eq!(found_quotes("οδος", "ΟΔΟΣ", 10).await, vec!["οδος"]);
    }

    /// A literal occurrence larger than one passage is refused instead of
    /// returned as an unbounded slice of the document.
    #[tokio::test]
    async fn find_refuses_an_occurrence_larger_than_a_passage() {
        let text = format!("{}é", "needle ".repeat(MAX_PASSAGE_BYTES / 7));
        assert!(text.len() > MAX_PASSAGE_BYTES);
        let (_temp, research, namespace, document_id) = research_with_document(&text).await;

        let error = research
            .find(namespace, &document_id, &text, 1, 0)
            .await
            .unwrap_err();
        assert!(
            matches!(error, ResearchError::InvalidRange { .. }),
            "{error}"
        );

        // The same text with a bounded query still returns a bounded passage.
        let found = research
            .find(namespace, &document_id, "needle", 1, usize::MAX)
            .await
            .unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].quote(), "needle");
        assert!(found[0].citation.end_byte - found[0].citation.start_byte <= MAX_PASSAGE_BYTES);
    }

    /// A unit whose extractor range is empty covers nothing, and a passage is
    /// labelled only with the units that actually overlap it.
    #[tokio::test]
    async fn labels_come_only_from_units_that_cover_the_passage() {
        let extraction = Extraction {
            mime: "text/plain".into(),
            text: "aaaa".to_string(),
            units: Some(UnitSet {
                kind: UnitKind::Page,
                total: 3,
            }),
            locations: vec![
                Location {
                    number: 1,
                    start: 0,
                    end: 2,
                    sheet: None,
                },
                Location {
                    number: 2,
                    start: 2,
                    end: 2,
                    sheet: None,
                },
                Location {
                    number: 3,
                    start: 2,
                    end: 4,
                    sheet: Some("Sheet1".to_string()),
                },
            ],
            figures: Vec::new(),
            diagnostics: Diagnostics::default(),
        };
        let (_temp, research, namespace, document_id) = research_with_extraction(extraction).await;

        let whole = research
            .read(namespace, &document_id, None, 0, usize::MAX)
            .await
            .unwrap();
        assert_eq!(
            whole.labels,
            vec![
                UnitLabel {
                    number: 1,
                    sheet: None
                },
                UnitLabel {
                    number: 3,
                    sheet: Some("Sheet1".to_string())
                }
            ],
            "a unit with an empty range covers nothing"
        );

        let revision = outline_revision(&research, namespace, &document_id).await;
        let citation = Citation {
            collection_id: namespace.to_string(),
            document_id: document_id.clone(),
            document_name: "note.txt".into(),
            revision,
            start_byte: 2,
            end_byte: 4,
        };
        let cited = research.citation(namespace, &citation, 0).await.unwrap();
        assert_eq!(
            cited.labels,
            vec![UnitLabel {
                number: 3,
                sheet: Some("Sheet1".to_string())
            }],
            "only the unit that covers the cited bytes is named"
        );
        assert_eq!(cited.quote(), "aa");
    }

    /// A citation that starts or ends inside a character is refused, not
    /// snapped to whole characters.
    #[tokio::test]
    async fn citation_refuses_offsets_inside_a_character() {
        let text = "éclat de preuve";
        let (_temp, research, namespace, document_id) = research_with_document(text).await;
        let revision = outline_revision(&research, namespace, &document_id).await;
        let inside = |start_byte, end_byte| Citation {
            collection_id: namespace.to_string(),
            document_id: document_id.clone(),
            document_name: "note.txt".into(),
            revision: revision.clone(),
            start_byte,
            end_byte,
        };

        for (start_byte, end_byte) in [(1, 4), (0, 1), (1, 1)] {
            let error = research
                .citation(namespace, &inside(start_byte, end_byte), 10)
                .await
                .unwrap_err();
            assert!(
                matches!(error, ResearchError::InvalidRange { .. }),
                "bytes {start_byte}..{end_byte}: {error}"
            );
        }

        // The whole first character is a citation like any other.
        let cited = research
            .citation(namespace, &inside(0, 2), 0)
            .await
            .unwrap();
        assert_eq!(cited.quote(), "é");

        // A read that would start inside a character is refused too.
        let error = research
            .read(namespace, &document_id, None, 1, 10)
            .await
            .unwrap_err();
        assert!(
            matches!(error, ResearchError::InvalidRange { .. }),
            "{error}"
        );
    }

    // =================================================================
    // Scoped operations over a real collection
    // =================================================================

    use crate::extraction::{Extraction, UnitKind, UnitSet};
    use crate::storage::Storage;
    use std::sync::Arc;

    /// A research over one temporary collection holding one ready document
    /// with `text` as a single page.
    async fn research_with_document(
        text: &str,
    ) -> (tempfile::TempDir, Research, iroh_docs::NamespaceId, String) {
        research_with_extraction(Extraction {
            mime: "text/plain".into(),
            text: text.to_string(),
            units: Some(UnitSet {
                kind: UnitKind::Page,
                total: 1,
            }),
            locations: vec![Location {
                number: 1,
                start: 0,
                end: text.len(),
                sheet: None,
            }],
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
        let document_id = storage
            .write()
            .await
            .import_original(namespace, &path)
            .await
            .unwrap()
            .document
            .id;
        storage
            .write()
            .await
            .commit_extraction(namespace, &document_id, extraction)
            .await
            .unwrap();

        let research = Research::new(index, storage);
        (temp, research, namespace, document_id)
    }

    async fn outline_revision(
        research: &Research,
        namespace: iroh_docs::NamespaceId,
        id: &str,
    ) -> String {
        research.outline(namespace, id).await.unwrap().revision
    }

    /// A citation resolves to exactly the bytes it names, with its context
    /// bounded, whatever context the caller asks for.
    #[tokio::test]
    async fn citation_context_is_bounded_and_exact() {
        let text = format!("{} needle {}", "x".repeat(1_000), "y".repeat(100_000));
        let (_temp, research, namespace, document_id) = research_with_document(&text).await;
        let revision = outline_revision(&research, namespace, &document_id).await;

        let needle = text.find("needle").unwrap();
        let citation = Citation {
            collection_id: namespace.to_string(),
            document_id: document_id.clone(),
            document_name: "note.txt".into(),
            revision: revision.clone(),
            start_byte: needle,
            end_byte: needle + "needle".len(),
        };

        let passage = research
            .citation(namespace, &citation, usize::MAX)
            .await
            .unwrap();
        assert_eq!(passage.quote(), "needle");
        let window = passage.citation.end_byte - passage.citation.start_byte;
        assert!(
            window <= MAX_PASSAGE_BYTES,
            "an unbounded context stays inside one passage, got {window}"
        );
        assert!(
            window <= "needle".len() + 2 * MAX_CONTEXT_BYTES,
            "context is clamped on both sides"
        );
        assert!(passage.citation.start_byte < needle);
        assert!(passage.citation.end_byte > needle + "needle".len());
        assert!(passage.has_more_after);

        // A cited range larger than one passage is refused, not truncated.
        let huge = Citation {
            start_byte: 0,
            end_byte: MAX_PASSAGE_BYTES + 1,
            ..citation.clone()
        };
        let error = research.citation(namespace, &huge, 0).await.unwrap_err();
        assert!(
            matches!(error, ResearchError::InvalidRange { .. }),
            "{error}"
        );

        // A citation naming another revision is refused.
        let stale = Citation {
            revision: "not-the-revision".into(),
            ..citation
        };
        let error = research.citation(namespace, &stale, 100).await.unwrap_err();
        assert!(
            matches!(error, ResearchError::StaleRevision { .. }),
            "{error}"
        );
    }

    /// A quotation close to the maximum passage length keeps its bytes and
    /// stays a valid passage even with an unbounded context.
    #[tokio::test]
    async fn a_large_quotation_is_still_a_valid_passage() {
        // Multi-byte text, so a boundary mistake would be visible.
        let text = "ü".repeat(MAX_PASSAGE_BYTES);
        let (_temp, research, namespace, document_id) = research_with_document(&text).await;
        let revision = outline_revision(&research, namespace, &document_id).await;

        let quoted_len = MAX_PASSAGE_BYTES - 3;
        let citation = Citation {
            collection_id: namespace.to_string(),
            document_id: document_id.clone(),
            document_name: "note.txt".into(),
            revision,
            start_byte: 1_000,
            end_byte: 1_000 + quoted_len,
        };
        // `start_byte` and `end_byte` must be character boundaries: the text is
        // two bytes per character.
        let citation = Citation {
            start_byte: 1_000,
            end_byte: 1_000 + (quoted_len / 2) * 2,
            ..citation
        };

        let passage = research
            .citation(namespace, &citation, usize::MAX)
            .await
            .unwrap();
        assert_eq!(
            passage.quote(),
            text[citation.start_byte..citation.end_byte],
            "the cited bytes are returned verbatim"
        );
        assert!(
            passage.citation.end_byte - passage.citation.start_byte <= MAX_PASSAGE_BYTES,
            "the window stays within one passage"
        );
    }

    /// A literal find covers the whole text, is bounded, and keeps whole
    /// characters around its matches.
    #[tokio::test]
    async fn find_is_bounded_and_keeps_whole_characters() {
        let text = format!("{}é needle {}", "ü".repeat(20_000), "z".repeat(20_000));
        let (_temp, research, namespace, document_id) = research_with_document(&text).await;

        let found = research
            .find(namespace, &document_id, "NEEDLE", usize::MAX, usize::MAX)
            .await
            .unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].quote(), "needle");
        let window = found[0].citation.end_byte - found[0].citation.start_byte;
        assert!(
            window <= MAX_PASSAGE_BYTES,
            "an unbounded context stays inside one passage, got {window}"
        );
        let passage_text = found[0].text();
        assert!(passage_text.starts_with('ü') || passage_text.starts_with('é'));
    }

    /// The listing pages without reading evidence bodies, counts every match,
    /// and shows a known document that is still waiting for its content.
    #[tokio::test]
    async fn listing_pages_counts_and_shows_waiting_documents() {
        let temp = tempfile::tempdir().unwrap();
        let storage = Arc::new(RwLock::new(
            Storage::open(&temp.path().join("iroh")).await.unwrap(),
        ));
        let index = Arc::new(crate::search::open_index(&temp.path().join("search")).unwrap());
        let (namespace, _) = storage
            .write()
            .await
            .create_collection("Listing")
            .await
            .unwrap();

        for (name, bytes) in [
            ("b.txt", b"b".to_vec()),
            ("a.txt", b"a".to_vec()),
            ("c.txt", b"c".to_vec()),
        ] {
            let path = temp.path().join(name);
            std::fs::write(&path, bytes).unwrap();
            storage
                .write()
                .await
                .import_original(namespace, &path)
                .await
                .unwrap();
        }

        // A peer's membership entry whose record content has not arrived.
        let missing_record = iroh_blobs::Hash::new(b"arriving record");
        let waiting_id = iroh_blobs::Hash::new(b"arriving document").to_hex();
        {
            let storage = storage.write().await;
            let doc = storage.docs().open(namespace).await.unwrap().unwrap();
            doc.set_hash(
                storage.author_id(),
                crate::storage::doc_key(&waiting_id).into_bytes(),
                missing_record,
                32,
            )
            .await
            .unwrap();
            doc.close().await.unwrap();
        }

        let research = Research::new(index, storage);
        let first = research.documents(namespace, false, 0, 2).await.unwrap();
        assert_eq!(first.total, 4, "the waiting document is a member");
        assert_eq!(
            first
                .documents
                .iter()
                .map(|document| document.name.clone())
                .collect::<Vec<_>>(),
            vec![Some("a.txt".to_string()), Some("b.txt".to_string())],
            "named documents lead; a document with no name yet sorts after them"
        );

        let all = research.documents(namespace, false, 0, 10).await.unwrap();
        let waiting = all
            .documents
            .iter()
            .find(|document| document.id == waiting_id)
            .expect("a known document is never hidden while it waits");
        assert_eq!(waiting.status, DocumentStatus::WaitingForContent);
        assert!(waiting.name.is_none());
        assert!(!waiting.is_active());

        let page = research.documents(namespace, false, 2, 2).await.unwrap();
        assert_eq!(page.total, 4);
        assert_eq!(page.documents.len(), 2);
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

        let page = research.documents(namespace, false, 0, 10).await.unwrap();
        assert_eq!(page.total, 1);
        assert_eq!(page.documents[0].status, DocumentStatus::WaitingForContent);
        assert!(research
            .search(namespace, "anything", 10)
            .await
            .unwrap()
            .hits
            .is_empty());
    }

    /// A trashed document is not served by any scoped read.
    #[tokio::test]
    async fn trashed_documents_are_not_listed_or_read() {
        let (_temp, research, namespace, document_id) =
            research_with_document("some searchable text").await;
        let revision = outline_revision(&research, namespace, &document_id).await;

        research
            .storage
            .read()
            .await
            .trash_document(namespace, &document_id)
            .await
            .unwrap();

        assert_eq!(
            research
                .documents(namespace, false, 0, 10)
                .await
                .unwrap()
                .total,
            0
        );
        assert_eq!(
            research
                .documents(namespace, true, 0, 10)
                .await
                .unwrap()
                .total,
            1
        );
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
