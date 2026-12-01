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
    /// The document is known, but a record's content has not arrived yet.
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
            | Self::StaleRevision { document_id, .. } => Some(document_id),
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
                documents.push(summary_of(
                    &head,
                    evidence_available,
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
        let evidence_available = match head.evidence() {
            Some(evidence) => {
                let storage = self.storage.read().await;
                storage.blob_available(evidence).await?
            }
            None => false,
        };
        let partially_indexed =
            search::is_partially_indexed(&self.index, &collection_id, &head.id)?;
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
        if citation.end_byte > evidence.text.len() || citation.start_byte > citation.end_byte {
            return Err(ResearchError::InvalidRange {
                message: format!(
                    "bytes {}..{} are not a range of the {} -byte text",
                    citation.start_byte,
                    citation.end_byte,
                    evidence.text.len()
                ),
            });
        }
        let cited = citation.start_byte..citation.end_byte;
        if cited.len() > MAX_PASSAGE_BYTES {
            return Err(ResearchError::InvalidRange {
                message: format!(
                    "the citation is {} bytes, larger than the {MAX_PASSAGE_BYTES}-byte maximum passage",
                    cited.len()
                ),
            });
        }

        let span = context_window(&evidence.text, cited.clone(), context_bytes);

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
    /// case-insensitive and literal: query syntax is never interpreted.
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
            let span = context_window(&evidence.text, range.clone(), context_bytes);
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
    pub async fn figure(
        &self,
        collection: NamespaceId,
        document_id: &str,
        revision: &str,
        occurrence: usize,
    ) -> Result<FigurePayload, ResearchError> {
        let storage = self.storage.read().await;
        let figure = storage
            .figure(collection, document_id, revision, occurrence)
            .await?;
        match figure {
            Some(figure) => Ok(FigurePayload {
                mime: figure.mime,
                unit: figure.unit,
                bytes: figure.bytes,
            }),
            None => Err(self
                .figure_error(collection, document_id, revision, occurrence)
                .await),
        }
    }

    /// Explain why a figure could not be served.
    ///
    /// A document that is current and readable but has no such occurrence is
    /// told so as an out-of-range request, not as content that is still
    /// arriving.
    async fn figure_error(
        &self,
        collection: NamespaceId,
        document_id: &str,
        revision: &str,
        occurrence: usize,
    ) -> ResearchError {
        let storage = self.storage.read().await;
        let head = match storage.document_head(collection, document_id).await {
            Err(error) => return ResearchError::Storage(error),
            Ok(None) => {
                return ResearchError::NotFound {
                    document_id: document_id.to_string(),
                }
            }
            Ok(Some(head)) if head.record.is_none() => {
                return ResearchError::WaitingForContent {
                    document_id: document_id.to_string(),
                }
            }
            Ok(Some(head)) if !head.is_active() => {
                return ResearchError::NotFound {
                    document_id: document_id.to_string(),
                }
            }
            Ok(Some(head)) => head,
        };
        match head.revision() {
            None => ResearchError::NotExtracted {
                document_id: document_id.to_string(),
                message: "no extraction result".to_string(),
            },
            Some(current) if current != revision => ResearchError::StaleRevision {
                document_id: document_id.to_string(),
                revision: revision.to_string(),
            },
            Some(_) => match storage.evidence(collection, &head).await {
                Err(error) => ResearchError::Storage(error),
                Ok(None) => ResearchError::WaitingForContent {
                    document_id: document_id.to_string(),
                },
                Ok(Some(evidence)) => ResearchError::InvalidRange {
                    message: format!(
                        "document {document_id} has {} figure(s); occurrence {occurrence} is not one",
                        evidence.figures.len()
                    ),
                },
            },
        }
    }

    // =====================================================================
    // Shared resolution
    // =====================================================================

    /// Resolve an active document's current evidence, optionally checking that
    /// the caller is reading the revision it thinks it is.
    async fn ready_document(
        &self,
        collection: NamespaceId,
        document_id: &str,
        revision: Option<&str>,
    ) -> Result<(DocumentHead, Evidence), ResearchError> {
        let storage = self.storage.read().await;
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
                return Err(ResearchError::NotExtracted {
                    document_id: document_id.to_string(),
                    message: "no extraction result yet".to_string(),
                })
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

        if let (Some(expected), Some(current)) = (revision, head.revision()) {
            if expected != current {
                return Err(ResearchError::StaleRevision {
                    document_id: document_id.to_string(),
                    revision: expected.to_string(),
                });
            }
        }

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
/// `evidence_available` is whether the evidence blob is complete locally, and
/// `partially_indexed` is whether the document has an index record with partial
/// coverage (`None` when it has no index record).
fn summary_of(
    head: &DocumentHead,
    evidence_available: bool,
    partially_indexed: Option<bool>,
) -> DocumentSummary {
    let membership = head
        .record
        .as_ref()
        .map(|record| MembershipView::from(&record.membership));

    let status = match (&head.record, &head.result) {
        (None, _) | (_, ResultState::Unknown { .. }) => DocumentStatus::WaitingForContent,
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
fn context_window(text: &str, quoted: Range<usize>, context: usize) -> Range<usize> {
    let context = context.min(MAX_CONTEXT_BYTES);
    let mut start = floor_boundary(text, quoted.start.saturating_sub(context));
    let mut end = floor_boundary(text, quoted.end.saturating_add(context));

    // The quoted text itself comes first: a window that would exceed
    // MAX_PASSAGE_BYTES gives up its context, trailing before leading, rather
    // than cutting the bytes the caller asked about.
    if end.saturating_sub(start) > MAX_PASSAGE_BYTES {
        end = quoted.end.min(text.len());
        if end.saturating_sub(start) > MAX_PASSAGE_BYTES {
            start = quoted.start;
        }
    }
    start..end.max(start)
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
/// Matching is literal: no query syntax is interpreted. Both sides are folded
/// one character at a time, and the folded text carries one entry per original
/// character, so every position found in it maps back to a whole original
/// character: a match can never start or end inside the bytes of one, and a
/// query that folds to a different length than it lowercases in place still
/// finds its text.
pub fn literal_matches(haystack: &str, needle: &str, limit: usize) -> Vec<Range<usize>> {
    if limit == 0 {
        return Vec::new();
    }
    let needle_folded = fold(needle);
    if needle_folded.is_empty() {
        return Vec::new();
    }
    let folded = fold(haystack);
    if folded.len() < needle_folded.len() {
        return Vec::new();
    }

    // Both ends of every match are needed to map back to original bytes.
    let mut wanted: Vec<usize> = Vec::new();
    for (offset, _) in folded.match_indices(&needle_folded) {
        wanted.push(offset);
        wanted.push(offset + needle_folded.len());
        if wanted.len() / 2 > limit {
            break;
        }
    }
    if wanted.is_empty() {
        return Vec::new();
    }

    let mapped = map_offsets(haystack, &wanted);
    let mut matches = Vec::new();
    for pair in mapped.as_chunks::<2>().0 {
        let (start, end) = (pair[0], pair[1]);
        if start < end && haystack.is_char_boundary(start) && haystack.is_char_boundary(end) {
            matches.push(start..end);
        }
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
/// not full Unicode case folding (`ß` does not fold to `ss`), because every
/// folded character maps back to exactly one original character and that is
/// what keeps [`literal_matches`] offsets whole.
fn fold_char(character: char) -> impl Iterator<Item = char> {
    character.to_lowercase().map(|folded| {
        if folded == '\u{3c2}' {
            '\u{3c3}'
        } else {
            folded
        }
    })
}

/// Lowercase `text` one character at a time.
///
/// `str::to_lowercase` applies context rules (Greek final sigma depends on the
/// word's position) that differ from per-character folding, which would
/// desynchronize the folded text from the original character boundaries
/// [`map_offsets`] walks.
fn fold(text: &str) -> String {
    text.chars().flat_map(fold_char).collect()
}

/// Map byte offsets in `fold(text)` back to byte offsets in `text`.
///
/// Each original character contributes exactly one folded span, so an offset
/// inside a folded span becomes the offset of the whole original character.
/// Offsets past the end of the text map to its length.
fn map_offsets(text: &str, wanted: &[usize]) -> Vec<usize> {
    let mut mapped = Vec::with_capacity(wanted.len());
    let mut next = 0;
    let mut folded_byte = 0;

    for (original_byte, character) in text.char_indices() {
        if next == wanted.len() {
            break;
        }
        let folded_len: usize = fold_char(character).map(char::len_utf8).sum();
        while next < wanted.len() && wanted[next] < folded_byte + folded_len {
            mapped.push(original_byte);
            next += 1;
        }
        folded_byte += folded_len;
    }
    let text_len = text.len();
    while next < wanted.len() {
        mapped.push(text_len);
        next += 1;
    }
    mapped
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn literal_matches_are_case_insensitive_byte_ranges() {
        let text = "Préface: the Café agrees. Another CAFÉ.";
        let matches = literal_matches(text, "café", 10);
        assert_eq!(matches.len(), 2);
        for range in &matches {
            assert_eq!(&text[range.clone()], &text[range.clone()]);
            assert_eq!(text[range.clone()].to_lowercase(), "café");
        }
        assert_eq!(&text[matches[0].clone()], "Café");
        assert_eq!(&text[matches[1].clone()], "CAFÉ");
    }

    #[test]
    fn literal_matches_keep_utf8_offsets_for_multibyte_text() {
        let text = "東京の報告書にはneedleが含まれる";
        let matches = literal_matches(text, "NEEDLE", 10);
        assert_eq!(matches.len(), 1);
        let range = matches[0].clone();
        assert_eq!(&text[range.clone()], "needle");
        assert_eq!(range.start, text.find("needle").unwrap());
        assert_ne!(range.start, text[..range.start].chars().count());
    }

    #[test]
    fn literal_matches_respect_the_limit_and_empty_queries() {
        let text = "needle needle needle";
        assert_eq!(literal_matches(text, "needle", 2).len(), 2);
        assert!(literal_matches(text, "", 10).is_empty());
        assert!(literal_matches(text, "absent", 10).is_empty());
    }

    #[test]
    fn labels_come_only_from_overlapping_units() {
        let evidence = Evidence {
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

        let labels = window(&evidence, "f.pdf", "c", "d", "r", 0, 4, None).unwrap();
        assert_eq!(
            labels.labels,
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
            "a blank unit with an empty range covers nothing"
        );

        let passage = window(&evidence, "f.pdf", "c", "d", "r", 0, 4, Some(2..4)).unwrap();
        assert_eq!(
            passage.labels,
            vec![UnitLabel {
                number: 3,
                sheet: Some("Sheet1".to_string())
            }]
        );
        assert_eq!(passage.quote(), "aa");
    }

    /// A query that lowercases to a different number of bytes than it occupies
    /// still finds its text, and never yields a range that is not whole
    /// characters of the original.
    #[test]
    fn literal_matches_handle_case_folding_that_changes_length() {
        // 'İ' (U+0130) lowercases to "i" plus a combining dot: two characters,
        // three bytes, from one two-byte character.
        let text = "aİb";
        let matches = literal_matches(text, "i\u{307}", 10);
        assert_eq!(matches.len(), 1);
        assert_eq!(&text[matches[0].clone()], "İ");

        // 'ẞ' (U+1E9E) lowercases to 'ß', three bytes to two.
        let text = "Straße";
        let matches = literal_matches(text, "ẞ", 10);
        assert_eq!(matches.len(), 1);
        assert_eq!(&text[matches[0].clone()], "ß");

        // A short haystack whose folded form is longer than its bytes still
        // matches.
        let text = "İ";
        let matches = literal_matches(text, "i\u{307}", 10);
        assert_eq!(matches.len(), 1);
        assert_eq!(&text[matches[0].clone()], "İ");
    }

    /// Every reported match is a slice of the original text and lowercases to
    /// the folded query, including for repeated and multi-byte text.
    #[test]
    fn literal_matches_are_always_whole_characters() {
        let text = "Repeated line: the café figures agree. Repeated line: the café figures agree.";
        let matches = literal_matches(text, "REPEATED LINE", 10);
        assert_eq!(matches.len(), 2, "repeated phrases are separate matches");
        for range in &matches {
            assert_eq!(&text[range.clone()], "Repeated line");
        }

        let matches = literal_matches(text, "CAFÉ", 10);
        assert_eq!(matches.len(), 2);
        for range in &matches {
            assert_eq!(&text[range.clone()], "café");
        }

        // The Greek final-sigma rule is contextual in `str::to_lowercase`;
        // folding one character at a time keeps offsets aligned.
        let text = "ΟΔΟΣ";
        let matches = literal_matches(text, "οδος", 10);
        assert_eq!(matches.len(), 1);
        assert_eq!(&text[matches[0].clone()], "ΟΔΟΣ");
    }

    // =================================================================
    // Scoped operations over a real collection
    // =================================================================

    use crate::extraction::{Extraction, UnitKind, UnitSet};
    use crate::storage::Storage;
    use std::sync::Arc;

    /// A research over one temporary collection holding one ready document
    /// with `text`.
    async fn research_with_document(
        text: &str,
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
        std::fs::write(&path, text).unwrap();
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
            .commit_extraction(
                namespace,
                &document_id,
                Extraction {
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
                },
            )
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
