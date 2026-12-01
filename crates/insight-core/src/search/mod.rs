//! The local search index: one milli record per active, ready document.
//!
//! The index is disposable and local. It is keyed by collection and document,
//! and stores the document's filename, the complete plain evidence text and the
//! revision of the result record that text came from. Everything the app does
//! with a hit — the exact quote, the citation, the passage — is served from
//! storage against that revision, so the index never becomes a second source of
//! truth and a rebuild never needs an extraction.

mod index_worker;

pub use index_worker::{spawn_index_worker, IndexWorkerHandle};

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result};
use bumpalo::Bump;
use fst::Streamer;

use http_client::policy::IpPolicy;
use milli::documents::mmap_from_objects;
use milli::heed::EnvOpenOptions;
use milli::progress::{EmbedderStats, Progress};
use milli::score_details::ScoringStrategy;
use milli::tokenizer::{SeparatorKind, TokenKind, Tokenizer};
use milli::update::new::indexer::{self, IndexOperations};
use milli::update::new::tokenizer_builder;
use milli::update::{IndexerConfig, MissingDocumentPolicy};
use milli::vector::RuntimeEmbedders;
use milli::{
    Condition, CreateOrOpen, FilterableAttributesRule, Index, IndexFilter, IndexFilterCondition,
    MatcherBuilder, MustStopProcessing, TermsMatchingStrategy, Token,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use time::OffsetDateTime;

/// Fields indexed for keyword search, in relevance order.
const SEARCHABLE_FIELDS: [&str; 2] = ["document_name", "content"];

/// Default map size for the LMDB environment (10 GB).
const DEFAULT_MAP_SIZE: usize = 10 * 1024 * 1024 * 1024;

/// An equality condition on an indexed field.
fn indexed_field_equals(field: &str, value: &str) -> IndexFilterCondition {
    IndexFilterCondition::Condition {
        fid: Token::from_raw_text(field.to_string()),
        op: Condition::Equal(Token::from_raw_text(value.to_string())),
    }
}

/// Restrict a search to one collection.
fn collection_filter(collection_id: &str) -> IndexFilter {
    IndexFilter::from(indexed_field_equals("collection_id", collection_id))
}

/// Open or create the local search index.
pub fn open_index(path: &Path) -> Result<Index> {
    std::fs::create_dir_all(path)?;

    let mut env_options = EnvOpenOptions::new();
    env_options.map_size(DEFAULT_MAP_SIZE);
    let env_options = env_options.read_txn_without_tls();

    let index = Index::new(env_options, path, CreateOrOpen::create_without_shards())
        .context("Failed to create milli index")?;

    let needs_setup = {
        let rtxn = index.read_txn()?;
        let searchable = index.user_defined_searchable_fields(&rtxn)?;
        let filterable = index.filterable_attributes_rules(&rtxn)?;
        let has_searchable = searchable.as_deref() == Some(SEARCHABLE_FIELDS.as_slice());
        let has_collection_filter = filterable.iter().any(|rule| {
            matches!(rule, FilterableAttributesRule::Field(field) if field == "collection_id")
        });
        let has_document_filter = filterable.iter().any(
            |rule| matches!(rule, FilterableAttributesRule::Field(field) if field == "document_id"),
        );
        !has_searchable || !has_collection_filter || !has_document_filter
    };

    if needs_setup {
        let indexer_config = IndexerConfig::default();
        let mut wtxn = index.write_txn()?;
        let mut settings = milli::update::Settings::new(&mut wtxn, &index, &indexer_config);
        settings.set_primary_key("id".to_string());
        settings.set_searchable_fields(
            SEARCHABLE_FIELDS
                .iter()
                .map(|field| field.to_string())
                .collect(),
        );
        settings.set_filterable_fields(vec![
            FilterableAttributesRule::Field("collection_id".to_string()),
            FilterableAttributesRule::Field("document_id".to_string()),
        ]);
        settings.execute(
            &MustStopProcessing::default(),
            &Progress::quiet(),
            &IpPolicy::danger_always_allow(),
            Arc::new(EmbedderStats::default()),
        )?;
        wtxn.commit()?;
        tracing::info!("Configured searchable and filterable attributes");
    }

    tracing::info!("Search index opened at {:?}", path);

    Ok(index)
}

// ============================================================================
// Indexing
// ============================================================================

/// External ID for an indexed document, unique within the search index.
///
/// The same document ID can occur in multiple collections, so the collection
/// is part of the identity.
pub fn document_external_id(collection_id: &str, document_id: &str) -> String {
    format!("{collection_id}_{document_id}")
}

/// One document to be indexed.
pub struct DocumentToIndex {
    /// Unique index ID, see [`document_external_id`].
    pub id: String,
    /// The document's original hash.
    pub document_id: String,
    /// Document filename, indexed as its own searchable field.
    pub document_name: String,
    /// The complete plain evidence text.
    pub content: String,
    /// Content hash of the effective `result/<id>` entry.
    pub result_revision: String,
    /// Collection this document belongs to.
    pub collection_id: String,
}

/// A document as stored in the search index.
#[derive(Debug, Deserialize)]
pub struct IndexedDocument {
    /// Unique index ID, see [`document_external_id`].
    pub id: String,
    /// The document's original hash.
    pub document_id: String,
    /// Document filename.
    pub document_name: String,
    /// The complete plain evidence text.
    pub content: String,
    /// Content hash of the effective `result/<id>` entry.
    pub result_revision: String,
    /// Collection this document belongs to.
    pub collection_id: String,
    /// Whether part of the content exceeded milli's per-field token-position
    /// limit and is therefore not searchable.
    pub partially_indexed: bool,
}

impl IndexedDocument {
    /// Deserialize an indexed document from its stored JSON fields.
    pub fn from_document(document: Map<String, Value>) -> Result<Self> {
        serde_json::from_value(Value::Object(document))
            .context("indexed document does not match the search schema")
    }
}

/// Maximum documents per indexing batch. Whole-document content is larger
/// than typical milli records, so batches stay small.
const BATCH_DOCUMENT_SIZE: usize = 20;

/// Index multiple documents in batches.
pub fn index_documents_batch(
    index: &Index,
    indexer_config: &IndexerConfig,
    documents: Vec<DocumentToIndex>,
) -> Result<()> {
    if documents.is_empty() {
        return Ok(());
    }

    let total = documents.len();
    let num_batches = total.div_ceil(BATCH_DOCUMENT_SIZE);
    for (batch_idx, batch) in documents.chunks(BATCH_DOCUMENT_SIZE).enumerate() {
        index_document_batch(index, indexer_config, batch)?;
        tracing::debug!(
            "Indexed batch {}/{} ({} documents)",
            batch_idx + 1,
            num_batches,
            batch.len()
        );
    }

    tracing::debug!("Indexed {} documents total", total);

    Ok(())
}

/// Index a batch of whole documents.
fn index_document_batch(
    index: &Index,
    indexer_config: &IndexerConfig,
    documents: &[DocumentToIndex],
) -> Result<()> {
    let partially_indexed = {
        let rtxn = index.read_txn()?;
        documents
            .iter()
            .map(|document| exceeds_position_limit(index, &rtxn, &document.content))
            .collect::<Result<Vec<_>>>()?
    };

    let json_docs: Vec<Map<String, Value>> = documents
        .iter()
        .zip(partially_indexed)
        .map(|(document, partially_indexed)| {
            let mut m = Map::new();
            m.insert("id".to_string(), Value::String(document.id.clone()));
            m.insert(
                "document_id".to_string(),
                Value::String(document.document_id.clone()),
            );
            m.insert(
                "document_name".to_string(),
                Value::String(document.document_name.clone()),
            );
            m.insert(
                "content".to_string(),
                Value::String(document.content.clone()),
            );
            m.insert(
                "result_revision".to_string(),
                Value::String(document.result_revision.clone()),
            );
            m.insert(
                "collection_id".to_string(),
                Value::String(document.collection_id.clone()),
            );
            m.insert(
                "partially_indexed".to_string(),
                Value::Bool(partially_indexed),
            );
            m
        })
        .collect();

    index_documents(index, indexer_config, json_docs)
}

/// Whether any token in `text` would land beyond milli's per-field position
/// limit, leaving the rest of the text out of the search index.
///
/// milli drops indexable words whose token position reaches
/// [`MAX_POSITION_PER_ATTRIBUTE`](milli::MAX_POSITION_PER_ATTRIBUTE). The
/// position progression below mirrors milli's document tokenizer for one
/// string field: hard separators advance by eight positions, other token
/// transitions by one, and the first word starts at zero.
fn exceeds_position_limit(index: &Index, rtxn: &milli::heed::RoTxn, text: &str) -> Result<bool> {
    let stop_words = index.stop_words(rtxn)?;
    let separators = index.allowed_separators(rtxn)?;
    let separators: Option<Vec<_>> = separators
        .as_ref()
        .map(|separators| separators.iter().map(String::as_str).collect());
    let dictionary = index.dictionary(rtxn)?;
    let dictionary: Option<Vec<_>> = dictionary
        .as_ref()
        .map(|dictionary| dictionary.iter().map(String::as_str).collect());

    let mut builder = tokenizer_builder(
        stop_words.as_ref(),
        separators.as_deref(),
        dictionary.as_deref(),
    );
    let tokenizer = builder.build();

    Ok(token_positions_overflow(tokenizer.tokenize(text)))
}

/// Whether an indexable word at or beyond the position limit appears in the
/// token stream. Positions follow milli's `process_tokens` ordering.
fn token_positions_overflow<'a>(tokens: impl Iterator<Item = milli::tokenizer::Token<'a>>) -> bool {
    let mut position = 0_u32;
    let mut previous_kind = None;

    for token in tokens.skip_while(|token| token.is_separator()) {
        match token.kind {
            TokenKind::Word | TokenKind::StopWord if !token.lemma().is_empty() => {
                position += match previous_kind {
                    Some(TokenKind::Separator(SeparatorKind::Hard)) => 8,
                    Some(_) => 1,
                    None => 0,
                };
                previous_kind = Some(token.kind);
            }
            TokenKind::Separator(SeparatorKind::Hard) => {
                previous_kind = Some(token.kind);
            }
            TokenKind::Separator(SeparatorKind::Soft)
                if previous_kind != Some(TokenKind::Separator(SeparatorKind::Hard)) =>
            {
                previous_kind = Some(token.kind);
            }
            _ => {}
        }

        if token.is_word() {
            let lemma = token.lemma().trim();
            if !lemma.is_empty()
                && lemma.len() <= milli::MAX_WORD_LENGTH
                && position >= milli::MAX_POSITION_PER_ATTRIBUTE
            {
                return true;
            }
        }
    }

    false
}

#[allow(clippy::result_large_err)]
fn index_documents(
    index: &Index,
    indexer_config: &IndexerConfig,
    json_docs: Vec<Map<String, Value>>,
) -> Result<()> {
    let mmap = mmap_from_objects(json_docs);

    let rtxn = index.read_txn()?;
    let db_fields_ids_map = index.fields_ids_map(&rtxn)?;
    let mut new_fields_ids_map = db_fields_ids_map.clone();

    let mut operation = IndexOperations::new();
    operation.replace_documents(&mmap, MissingDocumentPolicy::Create)?;

    let indexer_alloc = Bump::new();
    let must_stop = MustStopProcessing::default();
    let (document_changes, operation_stats, primary_key) = operation.into_changes(
        &indexer_alloc,
        index,
        &rtxn,
        None,
        &mut new_fields_ids_map,
        &must_stop,
        Progress::quiet(),
        None,
    )?;

    if let Some(error) = operation_stats.into_iter().find_map(|stat| stat.error) {
        anyhow::bail!("Document operation error: {}", error);
    }

    let mut wtxn = index.write_txn()?;

    indexer_config
        .thread_pool
        .install(|| {
            indexer::index(
                &mut wtxn,
                index,
                &indexer_config.thread_pool,
                indexer_config.grenad_parameters(),
                &db_fields_ids_map,
                new_fields_ids_map,
                primary_key,
                &document_changes,
                RuntimeEmbedders::default(), // no embedders: keyword-only index
                &must_stop,
                &Progress::quiet(),
                &IpPolicy::danger_always_allow(),
                &EmbedderStats::default(),
            )
        })
        .map_err(|e| anyhow::anyhow!("Thread pool error: {}", e))??;

    wtxn.commit()?;

    Ok(())
}

// ============================================================================
// Search
// ============================================================================

/// One ranked document hit, with byte offsets into its evidence text.
pub struct SearchHit {
    /// Internal milli document ID.
    pub doc_id: u32,
    /// Relevance score details.
    pub scores: Vec<milli::score_details::ScoreDetails>,
    /// The document's original hash.
    pub document_id: String,
    /// Document filename.
    pub document_name: String,
    /// Content hash of the result record this text came from.
    pub result_revision: String,
    /// Whether part of the content is outside the search index's coverage.
    pub partially_indexed: bool,
    /// A bounded passage around the first content match, when the content
    /// (not only the filename) matched.
    pub excerpt: Option<SearchExcerpt>,
}

/// A bounded passage of an indexed document's content containing a match.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SearchExcerpt {
    /// The excerpt's exact text.
    pub text: String,
    /// Half-open UTF-8 byte range of the excerpt in the evidence text.
    pub start_byte: usize,
    /// Half-open UTF-8 byte range of the excerpt in the evidence text.
    pub end_byte: usize,
    /// Total evidence text length in bytes.
    pub total_bytes: usize,
    /// The first content match inside the excerpt.
    pub quote: SearchQuote,
}

/// The exact text a search query matched in a document's content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SearchQuote {
    /// The exact matched substring.
    pub text: String,
    /// Start byte of the match (inclusive).
    pub start_byte: usize,
    /// End byte of the match (exclusive).
    pub end_byte: usize,
}

/// Search results with pagination info.
pub struct SearchResults {
    pub hits: Vec<SearchHit>,
    pub total_hits: usize,
}

/// Parameters for searching the index.
pub struct SearchParams<'a> {
    /// The query.
    pub query: &'a str,
    /// Maximum hits to return.
    pub limit: usize,
    /// Hits to skip.
    pub offset: usize,
    /// The collection whose documents are searched.
    pub collection_id: &'a str,
}

/// Reach of one search excerpt: bytes of surrounding context kept before the
/// match, and the excerpt's maximum size.
const EXCERPT_BYTES: usize = 1_600;
/// Bytes of context kept before the matching text when possible.
const EXCERPT_CONTEXT_BEFORE: usize = 400;

/// The number of documents in the index.
pub fn get_document_count(index: &Index) -> Result<u64> {
    let rtxn = index.read_txn()?;
    Ok(index.number_of_documents(&rtxn)?)
}

/// The global score of a list of score details.
pub fn compute_hit_score(scores: &[milli::score_details::ScoreDetails]) -> f64 {
    milli::score_details::ScoreDetails::global_score(scores.iter())
}

/// Execute a keyword search against the milli index.
///
/// Returns one ranked entry per document, with a bounded excerpt around the
/// first content match when the content (not only the name) matched. All
/// offsets are UTF-8 byte offsets into the indexed evidence text.
pub fn search_index(index: &Index, params: SearchParams<'_>) -> Result<SearchResults> {
    let SearchParams {
        query,
        limit,
        offset,
        collection_id,
    } = params;

    let rtxn = index.read_txn()?;
    let result = execute_search(index, &rtxn, query, limit, offset, collection_id)?;
    let total_hits = result.candidates.len() as usize;

    let stop_words = index.stop_words(&rtxn)?;
    let separators = index.allowed_separators(&rtxn)?;
    let separators: Option<Vec<_>> = separators
        .as_ref()
        .map(|separators| separators.iter().map(String::as_str).collect());
    let dictionary = index.dictionary(&rtxn)?;
    let dictionary: Option<Vec<_>> = dictionary
        .as_ref()
        .map(|dictionary| dictionary.iter().map(String::as_str).collect());
    // The matcher owns the tokenizer it analyzes the text with; reading the
    // lemmas a match ended in needs a second one with the same settings.
    let mut matcher_settings = tokenizer_builder(
        stop_words.as_ref(),
        separators.as_deref(),
        dictionary.as_deref(),
    );
    let matcher_builder = MatcherBuilder::new(result.matching_words, matcher_settings.build());
    let mut match_settings = tokenizer_builder(
        stop_words.as_ref(),
        separators.as_deref(),
        dictionary.as_deref(),
    );
    let match_tokenizer = match_settings.build();

    let mut hits = Vec::with_capacity(result.documents_ids.len());
    for (doc_id, scores) in result.documents_ids.into_iter().zip(result.document_scores) {
        let document = get_indexed_document(index, &rtxn, doc_id)?
            .with_context(|| format!("search hit references missing indexed document {doc_id}"))?;
        let excerpt = excerpt_around_match(&matcher_builder, &match_tokenizer, &document.content);

        hits.push(SearchHit {
            doc_id,
            scores,
            document_id: document.document_id,
            document_name: document.document_name,
            result_revision: document.result_revision,
            partially_indexed: document.partially_indexed,
            excerpt,
        });
    }

    Ok(SearchResults { hits, total_hits })
}

/// Execute a milli search, returning its raw result set.
fn execute_search(
    index: &Index,
    rtxn: &milli::heed::RoTxn,
    query: &str,
    limit: usize,
    offset: usize,
    collection_id: &str,
) -> Result<milli::SearchResult> {
    let fields_ids_map = index.fields_ids_map(rtxn)?;
    let progress = Progress::quiet();
    let mut search = milli::Search::new(
        rtxn,
        index,
        &fields_ids_map,
        "insight",
        OffsetDateTime::now_utc(),
        &progress,
    );
    search.query(query);
    search.limit(limit);
    search.offset(offset);
    search.scoring_strategy(ScoringStrategy::Detailed);
    search.exhaustive_number_hits(true);
    search.terms_matching_strategy(TermsMatchingStrategy::Last);
    search.filter(Some(collection_filter(collection_id)));

    Ok(search.execute()?)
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

/// The end of the match milli reported at `start`.
///
/// milli's match bounds are two different measures: `start` is a byte offset
/// of this text, the first byte of the first matched token, while `length` is
/// the byte length of the matched characters of the *normalized* lemma the
/// tokenizer produced. With diacritics stripped and the text lowercased, `café`
/// is five bytes here and four there, so adding `length` to `start` ends inside
/// `é`: milli's own highlighting has to map a character count back onto the
/// text for the same reason. The character count is recovered by walking the
/// tokenizer's lemmas from `start` until they have covered `length` bytes — the
/// prefix sum milli built the length from — and the end is then that many
/// characters of this text, so it is always a character boundary.
fn match_end(text: &str, tokenizer: &Tokenizer<'_>, start: usize, length: usize) -> Option<usize> {
    let remaining = text.get(start..)?;
    let mut covered = 0;
    let mut characters = 0;
    'tokens: for token in tokenizer.tokenize(remaining) {
        for character in token.lemma().chars() {
            if covered >= length {
                break 'tokens;
            }
            covered += character.len_utf8();
            characters += 1;
        }
    }

    let end = remaining
        .char_indices()
        .nth(characters)
        .map_or(text.len(), |(index, _)| start + index);
    (end > start).then_some(end)
}

/// A bounded excerpt around the first content match, or `None` when the
/// document matched only by its name.
fn excerpt_around_match(
    builder: &MatcherBuilder<'_>,
    tokenizer: &Tokenizer<'_>,
    text: &str,
) -> Option<SearchExcerpt> {
    let mut matcher = builder.build(text, None);
    let bounds = matcher.matches(&[]);
    let first = bounds.first()?;

    let start_byte = first.start;
    // A match longer than one excerpt is quoted up to the excerpt's reach: the
    // passage stays bounded and the quote stays bytes of this text.
    let end_byte = match_end(text, tokenizer, start_byte, first.length)?.min(floor_boundary(
        text,
        start_byte.saturating_add(EXCERPT_BYTES),
    ));
    let quote = SearchQuote {
        text: text[start_byte..end_byte].to_string(),
        start_byte,
        end_byte,
    };

    let mut start = floor_boundary(
        text,
        quote.start_byte.saturating_sub(EXCERPT_CONTEXT_BEFORE),
    );
    let mut end = ceil_boundary(text, (start + EXCERPT_BYTES).min(text.len()));
    // The quote is always inside its own excerpt, even when the context before
    // it already fills the excerpt.
    end = end.max(quote.end_byte);
    if end - start < EXCERPT_BYTES && text.len() >= EXCERPT_BYTES {
        start = floor_boundary(text, end.saturating_sub(EXCERPT_BYTES));
    }
    end = end.max(start);

    Some(SearchExcerpt {
        text: text[start..end].to_string(),
        start_byte: start,
        end_byte: end,
        total_bytes: text.len(),
        quote,
    })
}

/// Get a document as a JSON object using an existing transaction.
pub fn get_document(
    index: &Index,
    rtxn: &milli::heed::RoTxn,
    doc_id: u32,
) -> Result<Option<Map<String, Value>>> {
    let fields_ids_map = index.fields_ids_map(rtxn)?;

    let docs = index.documents(rtxn, [doc_id])?;
    if let Some((_id, obkv)) = docs.first() {
        let obj = milli::all_obkv_to_json(obkv, &fields_ids_map)?;
        Ok(Some(obj))
    } else {
        Ok(None)
    }
}

/// Get a typed indexed document using an existing transaction.
pub fn get_indexed_document(
    index: &Index,
    rtxn: &milli::heed::RoTxn,
    doc_id: u32,
) -> Result<Option<IndexedDocument>> {
    get_document(index, rtxn, doc_id)?
        .map(IndexedDocument::from_document)
        .transpose()
}

/// Get a typed indexed document by its external ID.
pub fn get_indexed_document_by_external_id(
    index: &Index,
    external_id: &str,
) -> Result<Option<IndexedDocument>> {
    let rtxn = index.read_txn()?;
    indexed_document_by_external_id(index, &rtxn, external_id)
}

fn indexed_document_by_external_id(
    index: &Index,
    rtxn: &milli::heed::RoTxn,
    external_id: &str,
) -> Result<Option<IndexedDocument>> {
    let external_ids = index.external_documents_ids();
    match external_ids.get(rtxn, external_id)? {
        Some(internal_id) => get_indexed_document(index, rtxn, internal_id),
        None => Ok(None),
    }
}

/// Whether one document's search coverage is partial, when it is indexed.
///
/// Reads only the derived status field, not the document's content.
pub fn is_partially_indexed(
    index: &Index,
    collection_id: &str,
    document_id: &str,
) -> Result<Option<bool>> {
    Ok(partially_indexed_documents(index, collection_id, [document_id])?.remove(document_id))
}

/// Whether each of `document_ids` has partial search coverage, in one
/// transaction.
///
/// Documents with no index record are absent from the map. One read
/// transaction serves a whole listing page, so reading coverage does not cost
/// one transaction per document.
pub fn partially_indexed_documents<'a>(
    index: &Index,
    collection_id: &str,
    document_ids: impl IntoIterator<Item = &'a str>,
) -> Result<HashMap<String, bool>> {
    let ids: Vec<&str> = document_ids.into_iter().collect();
    if ids.is_empty() {
        return Ok(HashMap::new());
    }

    let rtxn = index.read_txn()?;
    let external_ids = index.external_documents_ids();

    let mut internal: Vec<u32> = Vec::with_capacity(ids.len());
    let mut by_internal: HashMap<u32, &str> = HashMap::with_capacity(ids.len());
    for document_id in ids {
        let external_id = document_external_id(collection_id, document_id);
        if let Some(doc_id) = external_ids.get(&rtxn, &external_id)? {
            internal.push(doc_id);
            by_internal.insert(doc_id, document_id);
        }
    }
    if internal.is_empty() {
        return Ok(HashMap::new());
    }

    let fields_ids_map = index.fields_ids_map(&rtxn)?;
    let field_id = fields_ids_map
        .id("partially_indexed")
        .context("indexed documents have no partially_indexed field")?;

    let mut statuses = HashMap::with_capacity(internal.len());
    for (doc_id, obkv) in index.documents(&rtxn, internal)? {
        let document_id = by_internal
            .get(&doc_id)
            .context("index returned a document that was not asked for")?;
        let value = obkv
            .get(field_id)
            .context("indexed document has no partially_indexed value")?;
        statuses.insert(
            (*document_id).to_string(),
            serde_json::from_slice(value)
                .context("indexed document has an invalid partially_indexed value")?,
        );
    }
    Ok(statuses)
}

/// Internal IDs of every indexed document in exactly `collection_id`.
fn indexed_document_ids_in_collection(index: &Index, collection_id: &str) -> Result<Vec<u32>> {
    let rtxn = index.read_txn()?;
    let result = execute_search(index, &rtxn, "", usize::MAX, 0, collection_id)?;
    Ok(result.documents_ids)
}

/// Source document IDs that are currently indexed in exactly `collection_id`.
pub fn indexed_document_ids(index: &Index, collection_id: &str) -> Result<HashSet<String>> {
    Ok(indexed_revisions(index, collection_id)?
        .into_keys()
        .collect())
}

/// What each of a collection's indexed documents holds: its result revision and
/// filename.
///
/// Read in one transaction and without reading any stored content, so a warm
/// start compares the index against storage's lightweight heads and re-indexes
/// only what actually changed.
pub fn indexed_identities(
    index: &Index,
    collection_id: &str,
) -> Result<HashMap<String, (String, String)>> {
    let rtxn = index.read_txn()?;
    let ids = execute_search(index, &rtxn, "", usize::MAX, 0, collection_id)?.documents_ids;
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let fields = index.fields_ids_map(&rtxn)?;
    let document_id = fields
        .id("document_id")
        .context("missing indexed document_id field")?;
    let document_name = fields
        .id("document_name")
        .context("missing indexed document_name field")?;
    let result_revision = fields
        .id("result_revision")
        .context("missing indexed result_revision field")?;
    index
        .documents(&rtxn, ids)?
        .into_iter()
        .map(|(_, fields)| {
            Ok((
                serde_json::from_slice(
                    fields
                        .get(document_id)
                        .context("missing indexed document ID")?,
                )?,
                (
                    serde_json::from_slice(
                        fields
                            .get(result_revision)
                            .context("missing indexed result revision")?,
                    )?,
                    serde_json::from_slice(
                        fields
                            .get(document_name)
                            .context("missing indexed document name")?,
                    )?,
                ),
            ))
        })
        .collect()
}

/// Result revisions for a collection's indexed documents, without reading their
/// text. A warm start compares these against storage's lightweight heads.
pub fn indexed_revisions(index: &Index, collection_id: &str) -> Result<HashMap<String, String>> {
    let rtxn = index.read_txn()?;
    let ids = execute_search(index, &rtxn, "", usize::MAX, 0, collection_id)?.documents_ids;
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let fields = index.fields_ids_map(&rtxn)?;
    let document_id = fields
        .id("document_id")
        .context("missing indexed document_id field")?;
    let result_revision = fields
        .id("result_revision")
        .context("missing indexed result_revision field")?;
    index
        .documents(&rtxn, ids)?
        .into_iter()
        .map(|(_, fields)| {
            Ok((
                serde_json::from_slice(
                    fields
                        .get(document_id)
                        .context("missing indexed document ID")?,
                )?,
                serde_json::from_slice(
                    fields
                        .get(result_revision)
                        .context("missing indexed result revision")?,
                )?,
            ))
        })
        .collect()
}

/// The revision and filename an index record currently holds for one document.
///
/// Reads only the two fields the reconciliation compares, not the content, so
/// deciding that a record is already current never reads a document body.
pub fn indexed_identity(
    index: &Index,
    collection_id: &str,
    document_id: &str,
) -> Result<Option<(String, String)>> {
    let external_id = document_external_id(collection_id, document_id);
    let rtxn = index.read_txn()?;
    let external_ids = index.external_documents_ids();
    let Some(doc_id) = external_ids.get(&rtxn, &external_id)? else {
        return Ok(None);
    };

    let fields_ids_map = index.fields_ids_map(&rtxn)?;
    let name = fields_ids_map
        .id("document_name")
        .context("indexed documents have no document_name field")?;
    let revision = fields_ids_map
        .id("result_revision")
        .context("indexed documents have no result_revision field")?;
    let documents = index.documents(&rtxn, [doc_id])?;
    let Some((_id, obkv)) = documents.first() else {
        return Ok(None);
    };
    Ok(Some((
        serde_json::from_slice(
            obkv.get(revision)
                .context("indexed document has no revision")?,
        )?,
        serde_json::from_slice(obkv.get(name).context("indexed document has no name")?)?,
    )))
}

/// Delete several documents' index records from one collection.
///
/// Deleting a record that is not there is not an error: the caller asks for the
/// collection to hold no record for these documents.
pub fn delete_documents(
    index: &Index,
    indexer_config: &IndexerConfig,
    collection_id: &str,
    document_ids: &[String],
) -> Result<()> {
    let mut external_ids: Vec<String> = Vec::with_capacity(document_ids.len());
    {
        let rtxn = index.read_txn()?;
        let external_documents_ids = index.external_documents_ids();
        for document_id in document_ids {
            let external_id = document_external_id(collection_id, document_id);
            if external_documents_ids.get(&rtxn, &external_id)?.is_some() {
                external_ids.push(external_id);
            }
        }
    }
    if external_ids.is_empty() {
        return Ok(());
    }
    delete_documents_by_id(index, indexer_config, &external_ids).map(|_| ())
}

/// Delete one document's index record in one collection.
pub fn delete_document(
    index: &Index,
    indexer_config: &IndexerConfig,
    collection_id: &str,
    document_id: &str,
) -> Result<bool> {
    let external_id = document_external_id(collection_id, document_id);
    delete_documents_by_id(index, indexer_config, &[external_id])
}

/// Delete every document index record in one collection.
pub fn delete_documents_by_collection(
    index: &Index,
    indexer_config: &IndexerConfig,
    collection_id: &str,
) -> Result<usize> {
    let ids = indexed_document_ids_in_collection(index, collection_id)?;
    if ids.is_empty() {
        return Ok(0);
    }

    let rtxn = index.read_txn()?;
    let external_ids: Vec<String> = ids
        .iter()
        .map(|&doc_id| {
            get_document(index, &rtxn, doc_id).and_then(|document| {
                document
                    .context("indexed document row is missing")?
                    .get("id")
                    .and_then(Value::as_str)
                    .map(String::from)
                    .context("indexed document has no id")
            })
        })
        .collect::<Result<_>>()?;
    drop(rtxn);

    let count = external_ids.len();
    delete_documents_by_id(index, indexer_config, &external_ids)?;
    tracing::info!(
        "Deleted {} documents from index for collection {}",
        count,
        collection_id
    );

    Ok(count)
}

/// A term with its document frequency.
#[derive(Debug, Clone)]
pub struct TermFrequency {
    pub term: String,
    pub doc_count: u64,
}

/// Get the most common terms in a collection (by document frequency).
///
/// Terms are sorted by frequency (descending) and limited to `limit` results.
pub fn get_collection_terms(
    index: &Index,
    collection_id: &str,
    limit: usize,
) -> Result<Vec<TermFrequency>> {
    let rtxn = index.read_txn()?;

    let fields_ids_map = index.fields_ids_map(&rtxn)?;
    let target_docs = collection_filter(collection_id).evaluate(&rtxn, index, &fields_ids_map)?;

    let fst = index.words_fst(&rtxn)?;

    let mut term_counts: Vec<TermFrequency> = Vec::new();

    let mut stream = fst.stream();
    while let Some(word_bytes) = stream.next() {
        let term = match std::str::from_utf8(word_bytes) {
            Ok(s) => s.to_string(),
            Err(_) => continue,
        };

        if term.len() < 3 {
            continue;
        }

        if let Some(word_bitmap) = index.word_docids.get(&rtxn, &term)? {
            let doc_count = word_bitmap.intersection_len(&target_docs);

            if doc_count > 0 {
                term_counts.push(TermFrequency { term, doc_count });
            }
        }
    }

    term_counts.sort_by_key(|t| std::cmp::Reverse(t.doc_count));
    term_counts.truncate(limit);

    Ok(term_counts)
}

/// Delete documents by their external IDs.
#[allow(clippy::result_large_err)]
fn delete_documents_by_id(
    index: &Index,
    indexer_config: &IndexerConfig,
    external_ids: &[String],
) -> Result<bool> {
    if external_ids.is_empty() {
        return Ok(false);
    }

    let document_ids_refs: Vec<&str> = external_ids.iter().map(|s| s.as_str()).collect();

    let rtxn = index.read_txn()?;
    let db_fields_ids_map = index.fields_ids_map(&rtxn)?;
    let mut new_fields_ids_map = db_fields_ids_map.clone();

    let mut operation = IndexOperations::new();
    operation.delete_documents_by_external_ids(&document_ids_refs);

    let indexer_alloc = Bump::new();
    let must_stop = MustStopProcessing::default();
    let (document_changes, operation_stats, primary_key) = operation.into_changes(
        &indexer_alloc,
        index,
        &rtxn,
        None,
        &mut new_fields_ids_map,
        &must_stop,
        Progress::quiet(),
        None,
    )?;

    if let Some(error) = operation_stats.into_iter().find_map(|stat| stat.error) {
        anyhow::bail!("Document deletion error: {}", error);
    }

    let mut wtxn = index.write_txn()?;

    indexer_config
        .thread_pool
        .install(|| {
            indexer::index(
                &mut wtxn,
                index,
                &indexer_config.thread_pool,
                indexer_config.grenad_parameters(),
                &db_fields_ids_map,
                new_fields_ids_map,
                primary_key,
                &document_changes,
                RuntimeEmbedders::default(),
                &must_stop,
                &Progress::quiet(),
                &IpPolicy::danger_always_allow(),
                &EmbedderStats::default(),
            )
        })
        .map_err(|e| anyhow::anyhow!("Thread pool error: {}", e))??;

    wtxn.commit()?;

    tracing::debug!("Deleted {} documents from index", external_ids.len());

    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_indexer_config() -> IndexerConfig {
        IndexerConfig::default()
    }

    /// A whole-document record for testing.
    fn make_document(
        document_id: &str,
        document_name: &str,
        content: &str,
        collection_id: &str,
    ) -> DocumentToIndex {
        DocumentToIndex {
            id: document_external_id(collection_id, document_id),
            document_id: document_id.to_string(),
            document_name: document_name.to_string(),
            content: content.to_string(),
            result_revision: "test-revision".to_string(),
            collection_id: collection_id.to_string(),
        }
    }

    fn search(index: &Index, collection_id: &str, query: &str) -> SearchResults {
        search_index(
            index,
            SearchParams {
                query,
                limit: 10,
                offset: 0,
                collection_id,
            },
        )
        .unwrap()
    }

    #[test]
    fn test_index_reopens() {
        let temp_dir = tempfile::tempdir().unwrap();
        let config = test_indexer_config();

        {
            let index = open_index(temp_dir.path()).unwrap();
            let document = make_document(
                "doc1",
                "test.pdf",
                "This is a test document about climate change.",
                "collection1",
            );
            index_documents_batch(&index, &config, vec![document]).unwrap();
        }

        let index = open_index(temp_dir.path()).unwrap();
        assert_eq!(search(&index, "collection1", "climate").hits.len(), 1);
    }

    #[test]
    fn test_index_and_search_document() {
        let temp_dir = tempfile::tempdir().unwrap();
        let index = open_index(temp_dir.path()).unwrap();
        let config = test_indexer_config();

        let document = make_document(
            "doc1",
            "test.pdf",
            "This is a test document about climate change.",
            "collection1",
        );
        index_documents_batch(&index, &config, vec![document]).unwrap();

        let rtxn = index.read_txn().unwrap();
        assert_eq!(index.number_of_documents(&rtxn).unwrap(), 1);

        let results = search(&index, "collection1", "climate");
        assert_eq!(results.hits.len(), 1);
        assert_eq!(results.hits[0].document_name, "test.pdf");
        assert_eq!(results.hits[0].document_id, "doc1");
        assert_eq!(results.hits[0].result_revision, "test-revision");
        assert!(!results.hits[0].partially_indexed);
    }

    #[test]
    fn test_document_name_is_a_separate_searchable_field() {
        let temp_dir = tempfile::tempdir().unwrap();
        let index = open_index(temp_dir.path()).unwrap();
        let config = test_indexer_config();

        let document = make_document(
            "doc1",
            "Climate_Report_2024.pdf",
            "Annual figures and tables.",
            "col1",
        );
        index_documents_batch(&index, &config, vec![document]).unwrap();

        let results = search(&index, "col1", "Climate_Report");
        assert_eq!(results.hits.len(), 1);
        let hit = &results.hits[0];
        assert_eq!(hit.document_name, "Climate_Report_2024.pdf");
        assert!(
            hit.excerpt.is_none(),
            "a name-only match must not fake a content excerpt"
        );

        let rtxn = index.read_txn().unwrap();
        let stored = get_indexed_document(&index, &rtxn, hit.doc_id)
            .unwrap()
            .unwrap();
        assert_eq!(stored.content, "Annual figures and tables.");
    }

    #[test]
    fn test_search_no_results() {
        let temp_dir = tempfile::tempdir().unwrap();
        let index = open_index(temp_dir.path()).unwrap();
        let config = test_indexer_config();

        let document = make_document("doc1", "test.pdf", "Hello world", "col1");
        index_documents_batch(&index, &config, vec![document]).unwrap();

        assert!(search(&index, "col1", "nonexistent").hits.is_empty());
    }

    #[test]
    fn test_search_is_scoped_to_one_collection() {
        let temp_dir = tempfile::tempdir().unwrap();
        let index = open_index(temp_dir.path()).unwrap();
        let config = test_indexer_config();

        let documents = vec![
            make_document("doc1", "a.pdf", "Climate research paper", "climate"),
            make_document("doc2", "b.pdf", "Climate news article", "news"),
            make_document("doc3", "c.pdf", "Climate policy document", "policy"),
        ];
        index_documents_batch(&index, &config, documents).unwrap();

        let climate_only = search(&index, "climate", "climate");
        assert_eq!(climate_only.hits.len(), 1);
        assert_eq!(climate_only.hits[0].document_name, "a.pdf");

        let news_only = search(&index, "news", "climate");
        assert_eq!(news_only.hits.len(), 1);
        assert_eq!(news_only.hits[0].document_name, "b.pdf");
    }

    #[test]
    fn test_search_excerpt_is_bounded_and_aligned_with_the_match() {
        let temp_dir = tempfile::tempdir().unwrap();
        let index = open_index(temp_dir.path()).unwrap();
        let config = test_indexer_config();

        let mut content = "filler words before the match ".repeat(80);
        content.push_str("unique needle appears here. ");
        content.push_str(&"filler words after the match ".repeat(80));
        let document = make_document("doc1", "report.pdf", &content, "col1");
        index_documents_batch(&index, &config, vec![document]).unwrap();

        let results = search(&index, "col1", "needle");
        assert_eq!(results.hits.len(), 1);
        let excerpt = results.hits[0]
            .excerpt
            .as_ref()
            .expect("content match has an excerpt");

        assert_eq!(excerpt.total_bytes, content.len());
        assert!(excerpt.text.contains("needle"));
        assert_eq!(
            excerpt.text,
            content[excerpt.start_byte..excerpt.end_byte],
            "the excerpt is an exact slice of the evidence text"
        );
        assert!(excerpt.start_byte > 0, "the excerpt keeps context before");
        assert_eq!(
            excerpt.quote.text,
            content[excerpt.quote.start_byte..excerpt.quote.end_byte]
        );
        assert!(
            excerpt.quote.start_byte >= excerpt.start_byte
                && excerpt.quote.end_byte <= excerpt.end_byte,
            "the quote is inside the excerpt"
        );
    }

    #[test]
    fn test_excerpt_offsets_are_utf8_bytes() {
        let temp_dir = tempfile::tempdir().unwrap();
        let index = open_index(temp_dir.path()).unwrap();
        let config = test_indexer_config();

        let content = "Préface déjà vu — 東京 — the needle appears after multi-byte text";
        let document = make_document("doc1", "unicode.pdf", content, "col1");
        index_documents_batch(&index, &config, vec![document]).unwrap();

        let results = search(&index, "col1", "needle");
        let quote = &results.hits[0].excerpt.as_ref().unwrap().quote;
        assert_eq!(quote.text, "needle");
        assert_eq!(quote.start_byte, content.find("needle").unwrap());
        assert_ne!(
            quote.start_byte,
            content[..content.find("needle").unwrap()].chars().count(),
            "offsets count bytes, not characters"
        );
    }

    /// A match on text whose normalized form differs from the stored bytes is
    /// quoted in the stored bytes: `café` is five bytes here and four in the
    /// tokenizer's lemma, so a length taken from the index would end inside
    /// `é`.
    #[test]
    fn test_excerpt_quote_is_exact_in_the_stored_bytes() {
        let temp_dir = tempfile::tempdir().unwrap();
        let index = open_index(temp_dir.path()).unwrap();
        let config = test_indexer_config();

        let content = "Résumé: les données provisoires.\n\
                       Repeated line: the café figures agree. The café again.";
        let document = make_document("doc1", "unicode.pdf", content, "col1");
        index_documents_batch(&index, &config, vec![document]).unwrap();

        // A word with diacritics, preceded by other multi-byte text.
        let needle = content.find("café").unwrap();
        let excerpt = search(&index, "col1", "café").hits[0]
            .excerpt
            .clone()
            .expect("the body matched");
        assert_eq!(excerpt.quote.text, "café");
        assert_eq!(excerpt.quote.start_byte, needle);
        assert_eq!(excerpt.quote.end_byte, needle + "café".len());

        // The query's last word is a prefix: the quote stops at the prefix.
        let excerpt = search(&index, "col1", "caf").hits[0]
            .excerpt
            .clone()
            .expect("the body matched");
        assert_eq!(excerpt.quote.text, "caf");

        // A multi-word query quotes its first match, which is a word like any
        // other: the excerpt reports one match, not a span of the document.
        let excerpt = search(&index, "col1", "café figures").hits[0]
            .excerpt
            .clone()
            .expect("the body matched");
        assert_eq!(excerpt.quote.text, "café");

        // Every quote is a slice of the stored text, and inside its excerpt.
        for query in ["café", "caf", "données", "Résumé", "provisoires"] {
            let hit = &search(&index, "col1", query).hits[0];
            let excerpt = hit.excerpt.as_ref().expect("the body matched");
            assert_eq!(
                excerpt.quote.text,
                content[excerpt.quote.start_byte..excerpt.quote.end_byte],
                "{query}"
            );
            assert!(
                excerpt.start_byte <= excerpt.quote.start_byte
                    && excerpt.quote.end_byte <= excerpt.end_byte,
                "{query}: the quote is inside the excerpt"
            );
        }
    }

    #[test]
    fn test_partially_indexed_document_keeps_full_content() {
        let temp_dir = tempfile::tempdir().unwrap();
        let index = open_index(temp_dir.path()).unwrap();
        let config = test_indexer_config();

        let mut content = "word ".repeat(66_000);
        content.push_str("tailmarker");
        let document = make_document("doc1", "long.pdf", &content, "col1");
        index_documents_batch(&index, &config, vec![document]).unwrap();

        let results = search(&index, "col1", "word");
        assert_eq!(results.hits.len(), 1, "early content stays searchable");
        let hit = &results.hits[0];
        assert!(hit.partially_indexed);
        assert_eq!(
            is_partially_indexed(&index, "col1", "doc1").unwrap(),
            Some(true)
        );

        let rtxn = index.read_txn().unwrap();
        let stored = get_indexed_document(&index, &rtxn, hit.doc_id)
            .unwrap()
            .unwrap();
        assert_eq!(
            stored.content, content,
            "the index keeps the complete evidence text"
        );
        assert!(search(&index, "col1", "tailmarker").hits.is_empty());
    }

    #[test]
    fn test_short_document_is_fully_indexed() {
        let temp_dir = tempfile::tempdir().unwrap();
        let index = open_index(temp_dir.path()).unwrap();
        let config = test_indexer_config();

        let document = make_document("doc1", "short.pdf", &"word ".repeat(1_000), "col1");
        index_documents_batch(&index, &config, vec![document]).unwrap();

        let results = search(&index, "col1", "word");
        assert_eq!(results.hits.len(), 1);
        assert!(!results.hits[0].partially_indexed);
        assert_eq!(
            is_partially_indexed(&index, "col1", "doc1").unwrap(),
            Some(false)
        );
        assert_eq!(
            is_partially_indexed(&index, "col1", "missing").unwrap(),
            None
        );
    }

    #[test]
    fn test_delete_document_record() {
        let temp_dir = tempfile::tempdir().unwrap();
        let index = open_index(temp_dir.path()).unwrap();
        let config = test_indexer_config();

        let documents = vec![
            make_document("doc1", "a.pdf", "First document", "col1"),
            make_document("doc2", "b.pdf", "Second document", "col1"),
        ];
        index_documents_batch(&index, &config, documents).unwrap();

        assert!(delete_document(&index, &config, "col1", "doc1").unwrap());

        let results = search(&index, "col1", "document");
        assert_eq!(results.hits.len(), 1);
        assert_eq!(results.hits[0].document_name, "b.pdf");
    }

    #[test]
    fn test_same_document_id_indexes_in_two_collections() {
        let temp_dir = tempfile::tempdir().unwrap();
        let index = open_index(temp_dir.path()).unwrap();
        let config = test_indexer_config();

        let documents = vec![
            make_document("doc1", "a.pdf", "Alpha findings", "col1"),
            make_document("doc1", "a.pdf", "Beta findings", "col2"),
        ];
        index_documents_batch(&index, &config, documents).unwrap();

        let both = indexed_revisions(&index, "col1").unwrap();
        assert_eq!(both.len(), 1);

        delete_document(&index, &config, "col1", "doc1").unwrap();
        assert!(search(&index, "col1", "alpha").hits.is_empty());
        assert_eq!(search(&index, "col2", "beta").hits.len(), 1);
    }

    #[test]
    fn test_delete_documents_by_collection() {
        let temp_dir = tempfile::tempdir().unwrap();
        let index = open_index(temp_dir.path()).unwrap();
        let config = test_indexer_config();

        let documents = vec![
            make_document("doc1", "a.pdf", "Document alpha", "col1"),
            make_document("doc2", "b.pdf", "Document beta", "col1"),
            make_document("doc3", "c.pdf", "Document gamma", "col2"),
        ];
        index_documents_batch(&index, &config, documents).unwrap();

        assert_eq!(
            delete_documents_by_collection(&index, &config, "col1").unwrap(),
            2
        );

        let results = search(&index, "col2", "document");
        assert_eq!(results.hits.len(), 1);
        assert_eq!(results.hits[0].document_name, "c.pdf");
    }

    #[test]
    fn test_indexed_revisions_are_per_collection() {
        let temp_dir = tempfile::tempdir().unwrap();
        let index = open_index(temp_dir.path()).unwrap();
        let config = test_indexer_config();

        let mut first = make_document("doc1", "a.pdf", "Alpha", "col1");
        first.result_revision = "revision-one".to_string();
        let mut second = make_document("doc1", "a.pdf", "Beta", "col2");
        second.result_revision = "revision-two".to_string();
        index_documents_batch(&index, &config, vec![first, second]).unwrap();

        assert_eq!(
            indexed_revisions(&index, "col1").unwrap().get("doc1"),
            Some(&"revision-one".to_string())
        );
        assert_eq!(
            indexed_revisions(&index, "col2").unwrap().get("doc1"),
            Some(&"revision-two".to_string())
        );
    }

    #[test]
    fn test_get_collection_terms_only_covers_the_collection() {
        let temp_dir = tempfile::tempdir().unwrap();
        let index = open_index(temp_dir.path()).unwrap();
        let config = test_indexer_config();

        let documents = vec![
            make_document(
                "doc1",
                "climate.pdf",
                "Climate research and environmental studies.",
                "research",
            ),
            make_document(
                "doc2",
                "finance.pdf",
                "Financial analysis and market trends.",
                "finance",
            ),
        ];
        index_documents_batch(&index, &config, documents).unwrap();

        let terms = get_collection_terms(&index, "research", 10).unwrap();
        assert!(terms.iter().any(|t| t.term == "climate"));
        assert!(!terms.iter().any(|t| t.term == "financial"));
    }
}
