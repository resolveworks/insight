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
use crate::search::{self, SearchParams};
use crate::storage::{
    DocumentHead, DocumentHeadPage, DocumentRecord, Evidence, FigureRef, Membership, ResultState,
    Storage,
};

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
    /// records for ordering and the selected extraction per listed document.
    /// No evidence text and no image bytes are read; a ready document's whole
    /// artifact is probed for completeness, and index coverage is read for the
    /// returned page in one transaction.
    ///
    /// A document whose membership record, extraction or evidence has not
    /// synced yet is listed as waiting for content or evidence: its entry is
    /// durable, so the collection knows the document, and hiding it would make
    /// a known document disappear.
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
                let evidence_available = match &head.result {
                    ResultState::Ready { revision, .. } => {
                        storage.artifact_complete(revision).await?
                    }
                    ResultState::Pending | ResultState::Unknown { .. } => false,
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
        let evidence_available = {
            let storage = self.storage.read().await;
            match &head.result {
                ResultState::Ready { revision, .. } => storage.artifact_complete(revision).await?,
                ResultState::Pending | ResultState::Unknown { .. } => false,
            }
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

    /// Whether this collection has a committed search record for an active
    /// document's current, locally available extraction. Does not read evidence
    /// bodies or run a ranked search.
    pub async fn is_search_ready(&self, collection: NamespaceId) -> Result<bool, ResearchError> {
        const BATCH_SIZE: usize = 64;
        let collection_id = collection.to_string();
        let mut after = None;
        loop {
            // In the usual case the first record is current. Batch the rest
            // so rejected records don't require a replica open apiece.
            let limit = if after.is_none() { 1 } else { BATCH_SIZE };
            let (mut ids, revisions): (Vec<_>, Vec<_>) = search::indexed_revision_page(
                &self.index,
                &collection_id,
                after.as_deref(),
                limit,
            )?
            .into_iter()
            .unzip();
            if ids.is_empty() {
                return Ok(false);
            }

            // The index transaction is closed before any storage await.
            let storage = self.storage.read().await;
            for head in storage.document_heads_for(collection, &ids).await? {
                if !head.is_active() {
                    continue;
                }
                if let ResultState::Ready { revision, .. } = head.result {
                    let position = ids
                        .binary_search(&head.id)
                        .expect("only requested document heads are returned");
                    if revision == revisions[position]
                        && storage.artifact_complete(&revision).await?
                    {
                        return Ok(true);
                    }
                }
            }
            if ids.len() < limit {
                return Ok(false);
            }
            after = ids.pop();
        }
    }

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
                // A hidden document and content that is not here are not
                // disclosed; a storage failure is not a verdict about the
                // query.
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
        let partially_indexed = if head.is_active() {
            search::extraction_index_coverage(
                &self.index,
                &collection.to_string(),
                document_id,
                &revision,
            )?
        } else {
            None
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

/// Build one document's listing summary.
///
/// `evidence_available` is whether the selected extraction's whole artifact is
/// complete locally and `partially_indexed` is whether the document has an
/// index record with partial coverage (`None` when it has no index record). No
/// evidence text and no image bytes are read to build it.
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
        partially_indexed,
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

        for (name, text) in [("b.txt", "b"), ("a.txt", "a"), ("c.txt", "c")] {
            let path = temp.path().join(name);
            std::fs::write(&path, text).unwrap();
            let prepared = storage
                .write()
                .await
                .prepare_import(namespace, &path)
                .await
                .unwrap();
            storage
                .write()
                .await
                .publish_import(
                    namespace,
                    prepared,
                    Extraction {
                        mime: "text/plain".into(),
                        text: text.to_string(),
                        figures: Vec::new(),
                        diagnostics: Diagnostics::default(),
                    },
                )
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

    #[tokio::test]
    async fn search_readiness_requires_a_current_committed_active_revision() {
        let text = "some searchable text";
        let (_temp, research, namespace, document_id) = research_with_document(text).await;
        let collection_id = namespace.to_string();
        let revision = research
            .current_revision(namespace, &document_id)
            .await
            .unwrap();
        let commit = |records: Vec<(&str, &str)>| {
            search::index_documents_batch(
                &research.index,
                &milli::update::IndexerConfig::default(),
                records
                    .into_iter()
                    .map(|(id, root)| search::DocumentToIndex {
                        id: search::document_external_id(&collection_id, id),
                        document_id: id.to_string(),
                        document_name: "note.txt".into(),
                        content: text.into(),
                        result_revision: root.to_string(),
                        collection_id: collection_id.clone(),
                    })
                    .collect(),
            )
            .unwrap();
        };

        // The published document is readable, but the writer has not committed
        // its revision (or indexing failed and never will).
        assert!(!research.is_search_ready(namespace).await.unwrap());
        commit(vec![(&document_id, "stale-revision")]);
        assert!(!research.is_search_ready(namespace).await.unwrap());

        // A peer can publish a selection before its artifact arrives locally.
        // Even a matching index record isn't enough in that case.
        let unavailable = Hash::new(b"not downloaded").to_hex();
        {
            let storage = research.storage.read().await;
            let doc = storage.docs().open(namespace).await.unwrap().unwrap();
            doc.set_bytes(
                storage.author_id(),
                crate::storage::selection_key(&document_id).into_bytes(),
                serde_json::to_vec(&crate::storage::SelectionRecord {
                    root: unavailable.clone(),
                    mime: "text/plain".into(),
                })
                .unwrap(),
            )
            .await
            .unwrap();
            doc.close().await.unwrap();
        }
        commit(vec![(&document_id, &unavailable)]);
        assert!(!research.is_search_ready(namespace).await.unwrap());
        research
            .storage
            .read()
            .await
            .select_extraction(namespace, &document_id, &revision)
            .await
            .unwrap();

        // A leftover index row sorting before the real document doesn't hide it.
        let missing_member = "0".repeat(64);
        commit(vec![
            (&missing_member, &revision),
            (&document_id, &revision),
        ]);
        assert!(research.is_search_ready(namespace).await.unwrap());
        let (other, _) = research
            .storage
            .read()
            .await
            .create_collection("Other")
            .await
            .unwrap();
        assert!(!research.is_search_ready(other).await.unwrap());

        // Simulate the window before the index removes the trashed document.
        research
            .storage
            .read()
            .await
            .trash_document(namespace, &document_id)
            .await
            .unwrap();
        assert!(!research.is_search_ready(namespace).await.unwrap());
    }

    /// A trashed document is not served by scoped tool reads.
    #[tokio::test]
    async fn trashed_documents_are_not_listed_or_read() {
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
