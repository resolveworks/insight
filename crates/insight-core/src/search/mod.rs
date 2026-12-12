//! The local catalog and search index: one milli record per collection member.
//!
//! The index is disposable and local. Catalog metadata is keyed by collection
//! and document and stored separately from optional evidence and its revision.
//! Exact quotes, citations and passages are served from storage against that
//! revision, so the index never becomes a second source of truth. Rebuilding
//! the index does not run an extractor.

mod index_worker;

pub use index_worker::{spawn_index_worker, IndexWorkerHandle};

use std::collections::{HashMap, HashSet};
use std::io::{BufWriter, Write};
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result};
use bumpalo::Bump;
use fst::Streamer;

use http_client::policy::IpPolicy;
use milli::documents::sort::recursive_sort;
use milli::heed::EnvOpenOptions;
use milli::progress::{EmbedderStats, Progress};
use milli::score_details::ScoringStrategy;
use milli::search::facet::ascending_facet_sort;
use milli::tokenizer::{SeparatorKind, TokenKind};
use milli::update::new::indexer::{self, IndexOperations};
use milli::update::new::tokenizer_builder;
use milli::update::{IndexerConfig, MissingDocumentPolicy};
use milli::vector::RuntimeEmbedders;
use milli::{
    AscDesc, Condition, CreateOrOpen, FilterableAttributesRule, Index, IndexFilter,
    IndexFilterCondition, MatcherBuilder, Member, MustStopProcessing, TermsMatchingStrategy, Token,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use time::OffsetDateTime;

use crate::research::{DocumentPage, DocumentStatus, DocumentSummary, MembershipView};

/// Fields indexed for keyword search, in relevance order.
const SEARCHABLE_FIELDS: [&str; 2] = ["document_name", "content"];
const FILTERABLE_FIELDS: [&str; 5] = [
    "collection_id",
    "document_id",
    "visible",
    "named",
    "research_ready",
];
const SORTABLE_FIELDS: [&str; 2] = ["document_name", "document_id"];

/// Default map size for the LMDB environment (10 GB).
const DEFAULT_MAP_SIZE: usize = 10 * 1024 * 1024 * 1024;

/// An equality condition on an indexed field.
fn indexed_field_equals(field: &str, value: &str) -> IndexFilterCondition {
    IndexFilterCondition::Condition {
        fid: Token::from_raw_text(field.to_string()),
        op: Condition::Equal(Token::from_raw_text(value.to_string())),
    }
}

/// Only active members whose selected, locally readable body has been indexed.
fn research_filter(collection_id: &str) -> IndexFilter {
    IndexFilter::from(IndexFilterCondition::And(vec![
        indexed_field_equals("collection_id", collection_id),
        indexed_field_equals("research_ready", "true"),
    ]))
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
        let txn = index.read_txn()?;
        index.primary_key(&txn)?.is_none()
    };
    if needs_setup {
        let indexer_config = IndexerConfig::default();
        let mut wtxn = index.write_txn()?;
        configure_catalog(&mut wtxn, &index, &indexer_config)?;
        wtxn.commit()?;
        tracing::info!("Configured searchable and filterable attributes");
    }

    tracing::info!("Search index opened at {:?}", path);

    Ok(index)
}

/// The complete settings of a fresh or explicitly rebuilt catalog.
fn configure_catalog<'i>(
    wtxn: &mut milli::heed::RwTxn<'i>,
    index: &'i Index,
    config: &IndexerConfig,
) -> Result<()> {
    let mut settings = milli::update::Settings::new(wtxn, index, config);
    settings.set_primary_key("id".to_string());
    settings.set_searchable_fields(
        SEARCHABLE_FIELDS
            .iter()
            .map(|field| field.to_string())
            .collect(),
    );
    settings.set_filterable_fields(
        FILTERABLE_FIELDS
            .map(|field| FilterableAttributesRule::Field(field.to_string()))
            .into(),
    );
    settings.set_sortable_fields(SORTABLE_FIELDS.map(str::to_string).into());
    settings.execute(
        &MustStopProcessing::default(),
        &Progress::quiet(),
        &IpPolicy::danger_always_allow(),
        Arc::new(EmbedderStats::default()),
    )?;
    Ok(())
}

// ============================================================================
// Indexing
// ============================================================================

/// External ID for an indexed document, unique within the search index.
///
/// The same document ID can occur in multiple collections, so the collection
/// is part of the identity.
pub fn document_external_id(collection_id: &str, document_id: &str) -> String {
    format!("{}{document_id}", collection_prefix(collection_id))
}

/// A collection member's catalog metadata, independent of indexed evidence.
pub(crate) struct CatalogDocument {
    pub collection_id: String,
    pub summary: DocumentSummary,
    pub selected_revision: Option<String>,
}

impl CatalogDocument {
    fn readable(&self) -> bool {
        matches!(self.summary.status, DocumentStatus::Ready { .. })
    }

    fn fields(self, id: String, research_ready: bool) -> Result<Map<String, Value>> {
        let mut fields = Map::from_iter([
            ("id".into(), id.into()),
            ("collection_id".into(), self.collection_id.into()),
            ("document_id".into(), self.summary.id.clone().into()),
            (
                "visible".into(),
                (!matches!(
                    self.summary.membership,
                    Some(MembershipView::Trashed { .. })
                ))
                .into(),
            ),
            ("named".into(), self.summary.name.is_some().into()),
            ("research_ready".into(), research_ready.into()),
            ("summary".into(), serde_json::to_value(&self.summary)?),
        ]);
        if let Some(name) = self.summary.name {
            fields.insert("document_name".into(), name.into());
        }
        if let Some(revision) = self.selected_revision {
            fields.insert("selected_revision".into(), revision.into());
        }
        Ok(fields)
    }
}

/// Evidence to attach to an existing catalog row for this exact selection.
pub(crate) struct DocumentBody {
    pub document_id: String,
    pub content: String,
    pub result_revision: String,
    pub collection_id: String,
}

/// An indexed evidence body and its identity.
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

/// Acknowledgement of a catalog metadata batch.
pub(crate) struct CatalogCommit {
    /// Whether each input row still needs its selected evidence indexed.
    pub needs_body: Vec<bool>,
    /// Collections whose catalog rows actually changed.
    pub changed_collections: HashSet<String>,
}

/// Commit catalog metadata, reporting which rows still need their selected
/// evidence indexed. Catalog-only rows are valid, including after a body write
/// fails. Only replace a row when clearing fields; otherwise update in place,
/// leaving a current indexed body untouched.
fn write_catalog_batch(
    index: &Index,
    indexer_config: &IndexerConfig,
    documents: Vec<CatalogDocument>,
) -> Result<(CatalogCommit, HashSet<String>)> {
    let mut changed_collections = HashSet::new();
    let mut changed_terms = HashSet::new();
    let mut needs_body = Vec::with_capacity(documents.len());
    let mut replacements = Vec::new();
    let mut updates = Vec::new();
    {
        let txn = index.read_txn()?;
        let fields = index.fields_ids_map(&txn)?;
        let external_ids = index.external_documents_ids();
        for document in documents {
            let id = document_external_id(&document.collection_id, &document.summary.id);
            let can_index = document.summary.is_active() && document.readable();
            let Some(internal_id) = external_ids.get(&txn, &id)? else {
                needs_body.push(can_index);
                changed_collections.insert(document.collection_id.clone());
                replacements.push(document.fields(id, false)?);
                continue;
            };
            let rows = index.documents(&txn, [internal_id])?;
            let (_, row) = rows.first().context("missing catalog row")?;
            let field = |name| fields.id(name).and_then(|id| row.get(id));
            let summary: DocumentSummary =
                serde_json::from_slice(field("summary").context("catalog row has no summary")?)?;
            let selected: Option<String> = field("selected_revision")
                .map(serde_json::from_slice)
                .transpose()?;
            let indexed: Option<String> = field("result_revision")
                .map(serde_json::from_slice)
                .transpose()?;
            let was_ready: bool = serde_json::from_slice(
                field("research_ready").context("catalog row has no Research eligibility")?,
            )?;
            let keep_body =
                document.readable() && indexed.is_some() && indexed == document.selected_revision;
            let research_ready = can_index && keep_body;
            needs_body.push(can_index && !keep_body);

            if (indexed.is_some() && !keep_body)
                || (summary.name.is_some() && document.summary.name.is_none())
                || (selected.is_some() && document.selected_revision.is_none())
            {
                if was_ready {
                    changed_terms.insert(document.collection_id.clone());
                }
                changed_collections.insert(document.collection_id.clone());
                replacements.push(document.fields(id, false)?);
            } else if summary != document.summary
                || selected != document.selected_revision
                || was_ready != research_ready
            {
                if was_ready != research_ready
                    || (research_ready && summary.name != document.summary.name)
                {
                    changed_terms.insert(document.collection_id.clone());
                }
                changed_collections.insert(document.collection_id.clone());
                updates.push(document.fields(id, research_ready)?);
            }
        }
    }
    index_documents(index, indexer_config, replacements, updates)?;
    Ok((
        CatalogCommit {
            needs_body,
            changed_collections,
        },
        changed_terms,
    ))
}

/// Attach whole evidence bodies and enable Research in the same commit.
fn index_bodies_batch(
    index: &Index,
    indexer_config: &IndexerConfig,
    bodies: Vec<DocumentBody>,
) -> Result<()> {
    let mut updates = Vec::with_capacity(bodies.len());
    {
        let txn = index.read_txn()?;
        let fields = index.fields_ids_map(&txn)?;
        let external_ids = index.external_documents_ids();
        for body in bodies {
            let id = document_external_id(&body.collection_id, &body.document_id);
            let internal_id = external_ids
                .get(&txn, &id)?
                .with_context(|| format!("missing catalog row for {id}"))?;
            let rows = index.documents(&txn, [internal_id])?;
            let (_, row) = rows.first().context("missing catalog row")?;
            let field = |name| fields.id(name).and_then(|id| row.get(id));
            let summary: DocumentSummary =
                serde_json::from_slice(field("summary").context("catalog row has no summary")?)?;
            let selection: String = serde_json::from_slice(
                field("selected_revision").context("catalog row has no readable selection")?,
            )?;
            anyhow::ensure!(
                summary.is_active()
                    && matches!(summary.status, DocumentStatus::Ready { .. })
                    && selection == body.result_revision,
                "catalog row for {id} is not ready for body {}",
                body.result_revision
            );
            let partial = exceeds_position_limit(index, &txn, &body.content)?;
            updates.push(Map::from_iter([
                ("id".into(), id.into()),
                ("content".into(), body.content.into()),
                ("result_revision".into(), body.result_revision.into()),
                ("partially_indexed".into(), partial.into()),
                ("research_ready".into(), true.into()),
            ]));
        }
    }
    index_documents(index, indexer_config, Vec::new(), updates)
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

fn stage_documents(documents: Vec<Map<String, Value>>) -> Result<Option<memmap2::Mmap>> {
    if documents.is_empty() {
        return Ok(None);
    }
    // Stage as milli does, but return temp-space failures to the caller
    // instead of panicking on the writer thread.
    let file = tempfile::tempfile().context("create index staging file")?;
    let mut writer = BufWriter::new(file);
    for document in documents {
        serde_json::to_writer(&mut writer, &document).context("write index staging file")?;
        writer
            .write_all(b"\n")
            .context("write index staging file")?;
    }
    let file = writer
        .into_inner()
        .map_err(|error| error.into_error())
        .context("flush index staging file")?;
    // SAFETY: this anonymous file has no other handles, and we never mutate
    // it after writing the payload. The read-only mapping keeps it alive.
    let mmap = unsafe { memmap2::Mmap::map(&file) }.context("map index staging file")?;
    Ok(Some(mmap))
}

#[allow(clippy::result_large_err)]
fn index_documents(
    index: &Index,
    indexer_config: &IndexerConfig,
    replacements: Vec<Map<String, Value>>,
    updates: Vec<Map<String, Value>>,
) -> Result<()> {
    if replacements.is_empty() && updates.is_empty() {
        return Ok(());
    }
    let replacements = stage_documents(replacements)?;
    let updates = stage_documents(updates)?;
    let rtxn = index.read_txn()?;
    let db_fields_ids_map = index.fields_ids_map(&rtxn)?;
    let mut new_fields_ids_map = db_fields_ids_map.clone();

    let mut operation = IndexOperations::new();
    if let Some(mmap) = &replacements {
        operation.replace_documents(mmap, MissingDocumentPolicy::Create)?;
    }
    if let Some(mmap) = &updates {
        operation.update_documents(mmap, MissingDocumentPolicy::Create)?;
    }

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
// Catalog reads
// ============================================================================

fn catalog_filter(collection_id: &str, include_trashed: bool, named_only: bool) -> IndexFilter {
    let mut conditions = vec![indexed_field_equals("collection_id", collection_id)];
    if !include_trashed {
        conditions.push(indexed_field_equals("visible", "true"));
    }
    if named_only {
        conditions.push(indexed_field_equals("named", "true"));
    }
    IndexFilter::from(IndexFilterCondition::And(conditions))
}

// Keep below milli's u8 query term IDs without silently ignoring later terms.
const MAX_CATALOG_QUERY_TERMS: usize = 128;

fn catalog_keywords(query: &str) -> Option<String> {
    // Pass only words, not milli's quoted/negative query syntax. Discarding
    // trailing separators also preserves last-word prefix matching.
    let mut builder = tokenizer_builder(None, None, None);
    let tokenizer = builder.build();
    let mut keywords = String::new();
    let words = tokenizer
        .tokenize(query)
        .filter(|token| token.is_word() && !token.lemma().is_empty());
    for (i, token) in words.enumerate() {
        let word = token.lemma();
        if i >= MAX_CATALOG_QUERY_TERMS || word.len() > milli::MAX_WORD_LENGTH {
            return None;
        }
        if i != 0 {
            keywords.push(' ');
        }
        keywords.push_str(word);
    }
    (!keywords.is_empty()).then_some(keywords)
}

// Use the bitmap exposed by milli's codec, without a separate roaring dependency.
type CatalogCandidates = <milli::RoaringBitmapCodec as milli::heed::BytesDecode<'static>>::DItem;

fn catalog_candidates(
    index: &Index,
    rtxn: &milli::heed::RoTxn,
    fields: &milli::FieldsIdsMap,
    collection_id: &str,
    include_trashed: bool,
    query: &str,
) -> Result<CatalogCandidates> {
    let query = query.trim();
    let filter = catalog_filter(collection_id, include_trashed, !query.is_empty());
    if query.is_empty() {
        return Ok(filter.evaluate(rtxn, index, fields)?);
    }
    let Some(keywords) = catalog_keywords(query) else {
        return Ok(CatalogCandidates::new());
    };
    let attributes = ["document_name".to_string()];
    let progress = Progress::quiet();
    let mut search = milli::Search::new(
        rtxn,
        index,
        fields,
        "insight",
        OffsetDateTime::now_utc(),
        &progress,
    );
    search
        .query(keywords)
        .searchable_attributes(&attributes)
        .terms_matching_strategy(TermsMatchingStrategy::All)
        .words_limit(MAX_CATALOG_QUERY_TERMS)
        .filter(Some(filter))
        .limit(0);
    Ok(search.execute_for_candidates(false)?)
}

/// All matching source IDs in the same view as [`catalog_page`], in unspecified
/// order. Only the ID field is decoded, not summaries or evidence bodies.
pub fn catalog_matching_ids(
    index: &Index,
    collection_id: &str,
    include_trashed: bool,
    query: &str,
) -> Result<Vec<String>> {
    let rtxn = index.read_txn()?;
    let fields = index.fields_ids_map(&rtxn)?;
    let candidates =
        catalog_candidates(index, &rtxn, &fields, collection_id, include_trashed, query)?;
    if candidates.is_empty() {
        return Ok(Vec::new());
    }
    let id = fields
        .id("document_id")
        .context("catalog has no document ID field")?;
    let rows = index.iter_documents(&rtxn, candidates)?;
    rows.map(|row| {
        let (_, row) = row?;
        Ok(serde_json::from_slice(
            row.get(id).context("catalog row has no document ID")?,
        )?)
    })
    .collect()
}

/// One alphabetic window of the local document catalog.
#[derive(Debug, Serialize)]
pub struct CatalogWindow {
    /// Rank at which this window starts, or zero when there are no matches.
    pub offset: usize,
    /// Exact number of matching documents before windowing.
    pub total: usize,
    /// Catalog summaries in filename order, with unnamed members last.
    pub documents: Vec<DocumentSummary>,
    /// LMDB transaction ID of the catalog snapshot, as a decimal string.
    pub version: String,
}

/// One unanchored catalog window, without the snapshot and offset metadata.
/// See [`catalog_window`] for matching and ordering.
pub fn catalog_page(
    index: &Index,
    collection_id: &str,
    include_trashed: bool,
    query: &str,
    offset: usize,
    limit: usize,
) -> Result<DocumentPage> {
    let window = catalog_window(
        index,
        collection_id,
        include_trashed,
        query,
        offset,
        limit,
        None,
    )?;
    Ok(DocumentPage {
        total: window.total,
        documents: window.documents,
    })
}

/// Read an alphabetic catalog window from one local index snapshot.
///
/// Blank input browses the selected view, with unnamed members last. Nonblank
/// input matches every keyword against known filenames only (prefixes and
/// typos allowed by milli); input with no words matches nothing. A matching
/// anchor overrides the requested offset with its rank. Otherwise the offset
/// is clamped to the last matching row, or zero when there are no matches.
pub fn catalog_window(
    index: &Index,
    collection_id: &str,
    include_trashed: bool,
    query: &str,
    offset: usize,
    limit: usize,
    anchor_document_id: Option<&str>,
) -> Result<CatalogWindow> {
    let rtxn = index.read_txn()?;
    let fields = index.fields_ids_map(&rtxn)?;
    let candidates =
        catalog_candidates(index, &rtxn, &fields, collection_id, include_trashed, query)?;
    let version = rtxn.id().to_string();
    let total = candidates.len() as usize;
    let mut offset = offset.min(total.saturating_sub(1));
    let mut anchor = match anchor_document_id {
        Some(id) => index
            .external_documents_ids()
            .get(&rtxn, document_external_id(collection_id, id))?
            .filter(|&id| candidates.contains(id)),
        None => None,
    };
    if total == 0 || (limit == 0 && anchor.is_none()) {
        return Ok(CatalogWindow {
            offset,
            total,
            documents: Vec::new(),
            version,
        });
    }

    // Walk milli's filename facets in order, appending the unnamed group.
    // Skip groups before sorting ties: recursive_sort with both fields would
    // open a secondary facet iterator even for each skipped singleton name.
    let (groups, unnamed) = if let Some(field_id) = fields.id("document_name") {
        let named = index.exists_faceted_documents_ids(&rtxn, field_id)?;
        let groups = ascending_facet_sort(
            &rtxn,
            index.facet_id_string_docids.remap_key_type(),
            field_id,
            &candidates & &named,
        )?;
        (Some(groups), &candidates - &named)
    } else {
        (None, candidates)
    };
    let groups = groups
        .into_iter()
        .flatten()
        .map(|group| group.map(|(ids, _)| ids))
        .chain(std::iter::once(Ok(unnamed)));
    let sort = [AscDesc::Asc(Member::Field("document_id".into()))];
    let mut ids = Vec::with_capacity(limit.min(total));
    let mut group_end = 0;
    for group in groups {
        let group = group?;
        let len = group.len() as usize;
        let group_start = group_end;
        group_end += len;
        let skip = match anchor {
            Some(id) if group.contains(id) => 0,
            None if offset < group_end && len != 0 => offset.saturating_sub(group_start),
            _ => continue,
        };
        if len == 1 {
            if anchor.take().is_some() {
                offset = group_start;
            }
            ids.extend(group.iter().take(limit - ids.len()));
        } else {
            let sorted = recursive_sort(index, &rtxn, &fields, &sort, &group)?;
            let mut sorted = sorted.iter()?;
            if let Some(anchor) = anchor.take() {
                for (rank, id) in sorted.by_ref().enumerate() {
                    if id? == anchor {
                        offset = group_start + rank;
                        if limit != 0 {
                            ids.push(anchor);
                        }
                        break;
                    }
                }
            }
            for id in sorted.skip(skip).take(limit - ids.len()) {
                ids.push(id?);
            }
        }
        if ids.len() == limit {
            break;
        }
    }
    let mut documents = Vec::with_capacity(ids.len());
    for row in index.iter_documents(&rtxn, ids)? {
        let (_, row) = row?;
        let field = |name| {
            fields
                .id(name)
                .and_then(|id| row.get(id))
                .with_context(|| format!("missing indexed value for {name}"))
        };
        let mut summary: DocumentSummary = serde_json::from_slice(field("summary")?)?;
        summary.partially_indexed = if serde_json::from_slice(field("research_ready")?)? {
            Some(serde_json::from_slice(field("partially_indexed")?)?)
        } else {
            None
        };
        documents.push(summary);
    }
    Ok(CatalogWindow {
        offset,
        total,
        documents,
        version,
    })
}

/// Visible catalog counts for the supplied collections, in input order.
/// Counts include unnamed members, exclude trash and ignore filename queries.
pub fn catalog_counts<'a>(
    index: &Index,
    collection_ids: impl IntoIterator<Item = &'a str>,
) -> Result<Vec<usize>> {
    let rtxn = index.read_txn()?;
    let fields = index.fields_ids_map(&rtxn)?;
    collection_ids
        .into_iter()
        .map(|id| {
            Ok(catalog_filter(id, false, false)
                .evaluate(&rtxn, index, &fields)?
                .len() as usize)
        })
        .collect()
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
    // The matcher owns the tokenizer it analyzes the text with. A tokenizer
    // that records each token's char map makes milli measure a match's length
    // in the stored text's own bytes: with a char map it sums the original
    // bytes of the matched characters instead of the normalized lemma's.
    let mut matcher_settings = tokenizer_builder(
        stop_words.as_ref(),
        separators.as_deref(),
        dictionary.as_deref(),
    );
    matcher_settings.create_char_map(true);
    let matcher_builder = MatcherBuilder::new(result.matching_words, matcher_settings.build());

    let mut hits = Vec::with_capacity(result.documents_ids.len());
    for (doc_id, scores) in result.documents_ids.into_iter().zip(result.document_scores) {
        let document = get_indexed_document(index, &rtxn, doc_id)?
            .with_context(|| format!("search hit references missing indexed document {doc_id}"))?;
        let excerpt = excerpt_around_match(&matcher_builder, &document.content);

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
    search.filter(Some(research_filter(collection_id)));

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
/// `start` is a byte offset of this text — the first byte of the first matched
/// token — and `length` is the byte length milli measured for the match. That
/// length is a length of *this* text only because the matcher's tokenizer
/// records a char map: milli then sums the original bytes of the matched
/// characters (`calc_byte_length` prefers `char_map` over the normalized
/// lemma), so the end is exact for diacritics, ligature expansions, combining
/// marks, prefixes and multi-token matches alike. A length that does not land
/// inside the text, or that lands inside a character, cannot be mapped back to
/// stored bytes; the match is then reported as having no body quote rather than
/// as a wrong one.
fn match_end(text: &str, start: usize, length: usize) -> Option<usize> {
    let end = start.checked_add(length)?;
    (end > start && end <= text.len() && text.is_char_boundary(start) && text.is_char_boundary(end))
        .then_some(end)
}

/// A bounded excerpt around the first content match, or `None` when the
/// document matched only by its name.
fn excerpt_around_match(builder: &MatcherBuilder<'_>, text: &str) -> Option<SearchExcerpt> {
    let mut matcher = builder.build(text, None);
    let bounds = matcher.matches(&[]);
    let first = bounds.first()?;

    let start_byte = first.start;
    // A match longer than one excerpt is quoted up to the excerpt's reach: the
    // passage stays bounded and the quote stays bytes of this text.
    let end_byte = match_end(text, start_byte, first.length)?.min(floor_boundary(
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

/// Get an indexed body and its metadata, if the catalog row holds a body.
pub fn get_indexed_document(
    index: &Index,
    rtxn: &milli::heed::RoTxn,
    doc_id: u32,
) -> Result<Option<IndexedDocument>> {
    get_document(index, rtxn, doc_id)?
        .filter(|fields| fields.contains_key("result_revision"))
        .map(IndexedDocument::from_document)
        .transpose()
}

/// Get an indexed body by its catalog row’s external ID.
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

/// Search coverage of the exact selected extraction, or `None` when the
/// catalog row does not qualify for Research. Only read the indexed flags
/// and revision; never deserialize the body to check coverage.
pub(crate) fn extraction_index_coverage(
    index: &Index,
    collection_id: &str,
    document_id: &str,
    revision: &str,
) -> Result<Option<bool>> {
    Ok(
        extractions_index_coverage(index, collection_id, [(document_id, revision)])?
            .remove(document_id),
    )
}

/// Read coverage for the requested revisions from one index snapshot.
pub(crate) fn extractions_index_coverage<'a>(
    index: &Index,
    collection_id: &str,
    documents: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Result<HashMap<String, bool>> {
    let rtxn = index.read_txn()?;
    let external_ids = index.external_documents_ids();
    let fields = index.fields_ids_map(&rtxn)?;
    let mut by_internal = HashMap::new();
    for (document_id, revision) in documents {
        let external_id = document_external_id(collection_id, document_id);
        if let Some(id) = external_ids.get(&rtxn, &external_id)? {
            by_internal.insert(id, (document_id, revision));
        }
    }
    let mut statuses = HashMap::with_capacity(by_internal.len());
    for (id, row) in index.documents(&rtxn, by_internal.keys().copied())? {
        let field = |name| {
            fields
                .id(name)
                .and_then(|id| row.get(id))
                .with_context(|| format!("missing indexed value for {name}"))
        };
        if !serde_json::from_slice::<bool>(field("research_ready")?)? {
            continue;
        }
        let (document_id, revision) = by_internal[&id];
        let indexed: String = serde_json::from_slice(field("result_revision")?)?;
        if indexed == revision {
            statuses.insert(
                document_id.to_string(),
                serde_json::from_slice(field("partially_indexed")?)?,
            );
        }
    }
    Ok(statuses)
}

/// The ID prefix every index record of one collection shares.
///
/// Collection and document IDs are content hashes in hexadecimal, so neither
/// contains the separator and a record's collection is unambiguous.
fn collection_prefix(collection_id: &str) -> String {
    format!("{collection_id}_")
}

/// External IDs of every index record in exactly `collection_id`.
///
/// The index's external-ID key space *is* the list of its records, so a
/// collection's records are found by their ID prefix: no placeholder query is
/// ranked, no score vector is built, and no document body is read for the
/// collection.
fn collection_external_ids(
    index: &Index,
    rtxn: &milli::heed::RoTxn,
    collection_id: &str,
) -> Result<Vec<String>> {
    let prefix = collection_prefix(collection_id);
    let external_ids = index.external_documents_ids();
    let mut ids = Vec::new();
    for result in external_ids.iter(rtxn)? {
        let (external_id, _) = result?;
        if external_id.starts_with(&prefix) {
            ids.push(external_id.to_string());
        }
    }
    Ok(ids)
}

/// Source document IDs that have catalog rows in exactly `collection_id`.
pub fn indexed_document_ids(index: &Index, collection_id: &str) -> Result<HashSet<String>> {
    let rtxn = index.read_txn()?;
    let prefix = collection_prefix(collection_id);
    collection_external_ids(index, &rtxn, collection_id)?
        .into_iter()
        .map(|id| {
            id.strip_prefix(&prefix)
                .map(str::to_string)
                .context("invalid collection id prefix")
        })
        .collect()
}

/// Delete several documents' index records from one collection.
///
/// Returns whether any records were deleted. Missing records are ignored.
pub fn delete_documents(
    index: &Index,
    indexer_config: &IndexerConfig,
    collection_id: &str,
    document_ids: &[String],
) -> Result<bool> {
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
    delete_documents_by_id(index, indexer_config, &external_ids)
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
    let external_ids = {
        let rtxn = index.read_txn()?;
        collection_external_ids(index, &rtxn, collection_id)?
    };
    if external_ids.is_empty() {
        return Ok(0);
    }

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
    let target_docs = research_filter(collection_id).evaluate(&rtxn, index, &fields_ids_map)?;
    if target_docs.is_empty() {
        return Ok(Vec::new());
    }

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

    fn make_document(
        document_id: &str,
        document_name: &str,
        content: &str,
        collection_id: &str,
    ) -> (CatalogDocument, DocumentBody) {
        (
            CatalogDocument {
                collection_id: collection_id.to_string(),
                selected_revision: Some("test-revision".to_string()),
                summary: DocumentSummary {
                    id: document_id.to_string(),
                    name: Some(document_name.to_string()),
                    membership: Some(MembershipView::Active),
                    imported_by: None,
                    imported_at: None,
                    status: DocumentStatus::Ready {
                        mime: "text/plain".to_string(),
                    },
                    partially_indexed: None,
                },
            },
            DocumentBody {
                document_id: document_id.to_string(),
                content: content.to_string(),
                result_revision: "test-revision".to_string(),
                collection_id: collection_id.to_string(),
            },
        )
    }

    fn index_documents_batch(
        index: &Index,
        config: &IndexerConfig,
        documents: Vec<(CatalogDocument, DocumentBody)>,
    ) -> Result<()> {
        let (catalog, bodies) = documents.into_iter().unzip();
        write_catalog_batch(index, config, catalog)?;
        index_bodies_batch(index, config, bodies)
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

    fn page_ids(page: &DocumentPage) -> Vec<&str> {
        page.documents.iter().map(|doc| doc.id.as_str()).collect()
    }

    #[test]
    fn catalog_filters_filenames_in_the_requested_collection_and_view() {
        let temp = tempfile::tempdir().unwrap();
        let index = open_index(temp.path()).unwrap();
        let config = test_indexer_config();
        index_documents_batch(
            &index,
            &config,
            vec![
                make_document("ready", "Climate Report.txt", "Evidence.", "docs"),
                make_document("body-only", "Notes.txt", "climate report", "docs"),
                make_document("missing-term", "Climate.txt", "report", "docs"),
                make_document("trash", "Archive Climate Report.txt", "Evidence.", "docs"),
                make_document("other", "Climate Report.txt", "Evidence.", "other"),
            ],
        )
        .unwrap();
        let (mut trash, _) = make_document("trash", "Archive Climate Report.txt", "", "docs");
        trash.summary.membership = Some(MembershipView::Trashed {
            by: "author".into(),
            at: "2024-01-01T00:00:00Z".into(),
        });
        let (mut waiting, _) = make_document("waiting", "Alpha Climmate Report.txt", "", "docs");
        waiting.selected_revision = None;
        waiting.summary.status = DocumentStatus::WaitingForContent;
        write_catalog_batch(&index, &config, vec![waiting, trash]).unwrap();

        let active = catalog_page(&index, "docs", false, " climate rep. ", 0, 10).unwrap();
        assert_eq!(active.total, 2);
        assert_eq!(
            page_ids(&active),
            ["waiting", "ready"],
            "even a typo match sorts by name"
        );
        assert_eq!(
            active.documents[0].status,
            DocumentStatus::WaitingForContent
        );
        assert_eq!(active.documents[0].partially_indexed, None);
        assert_eq!(active.documents[1].partially_indexed, Some(false));

        let all = catalog_page(&index, "docs", true, "\"climate\" -rep", 1, 1).unwrap();
        assert_eq!(all.total, 3);
        assert_eq!(page_ids(&all), ["trash"]);
        assert!(matches!(
            all.documents[0].membership,
            Some(MembershipView::Trashed { .. })
        ));
        assert_eq!(
            all.documents[0].partially_indexed, None,
            "retained bodies in trash are not searchable"
        );

        let symbols = catalog_page(&index, "docs", true, "--- ... \"", 0, 10).unwrap();
        assert_eq!(
            symbols,
            DocumentPage {
                total: 0,
                documents: vec![]
            }
        );
        let blank = catalog_page(&index, "docs", false, " \t ", 0, 10).unwrap();
        assert_eq!(blank.total, 4, "whitespace browses the visible catalog");
        assert_eq!(
            catalog_counts(&index, ["other", "docs", "empty"]).unwrap(),
            [1, 4, 0]
        );
    }

    #[test]
    fn catalog_orders_same_names_by_id_and_unnamed_members_last() {
        let temp = tempfile::tempdir().unwrap();
        let index = open_index(temp.path()).unwrap();
        let config = test_indexer_config();
        let unnamed = |id| {
            let (mut doc, _) = make_document(id, "", "", "docs");
            doc.selected_revision = None;
            doc.summary.name = None;
            doc.summary.membership = None;
            doc.summary.status = DocumentStatus::WaitingForContent;
            doc
        };
        write_catalog_batch(
            &index,
            &config,
            vec![
                unnamed("b"),
                make_document("z", "Notes.txt", "", "docs").0,
                make_document("c", "notes.txt", "", "docs").0,
                unnamed("a"),
            ],
        )
        .unwrap();

        let page = catalog_page(&index, "docs", false, "", 1, 3).unwrap();
        assert_eq!(page.total, 4);
        assert_eq!(page_ids(&page), ["z", "a", "b"]);
        assert_eq!(page.documents[1].name, None);
        assert_eq!(page.documents[1].membership, None);

        let order = ["c", "z", "a", "b"];
        let unanchored = catalog_window(&index, "docs", false, "", 0, 10, None).unwrap();
        for (rank, id) in order.iter().enumerate() {
            let anchored =
                catalog_window(&index, "docs", false, "", usize::MAX, 2, Some(id)).unwrap();
            assert_eq!(anchored.offset, rank);
            assert_eq!(anchored.total, order.len());
            assert_eq!(anchored.version, unanchored.version);
            assert_eq!(
                anchored
                    .documents
                    .iter()
                    .map(|doc| doc.id.as_str())
                    .collect::<Vec<_>>(),
                order[rank..order.len().min(rank + 2)]
            );
        }
        let count = catalog_window(&index, "docs", false, "", 0, 0, Some("z")).unwrap();
        assert_eq!(count.offset, 1);
        assert_eq!(count.total, 4);
        assert!(count.documents.is_empty());

        let filtered = catalog_page(&index, "docs", false, "not", 0, 10).unwrap();
        assert_eq!(filtered.total, 2);
        assert_eq!(page_ids(&filtered), ["c", "z"]);
        assert_eq!(catalog_counts(&index, ["docs"]).unwrap(), [4]);
    }

    #[test]
    fn catalog_returns_bounded_deep_windows_with_exact_totals() {
        let temp = tempfile::tempdir().unwrap();
        let index = open_index(temp.path()).unwrap();
        let config = test_indexer_config();
        let total = 10_000;
        let rows = (0..total)
            .rev()
            .map(|i| {
                let (mut row, _) = make_document(
                    &format!("id{i:05}"),
                    &format!("Note {i:05}.txt"),
                    "",
                    "docs",
                );
                row.summary.status = DocumentStatus::WaitingForEvidence;
                row
            })
            .collect();
        write_catalog_batch(&index, &config, rows).unwrap();

        for query in ["", "note"] {
            let last = catalog_page(&index, "docs", false, query, total - 2, 1).unwrap();
            assert_eq!(last.total, total);
            assert_eq!(page_ids(&last), ["id09998"]);
            let ids: HashSet<_> = catalog_matching_ids(&index, "docs", false, query)
                .unwrap()
                .into_iter()
                .collect();
            assert_eq!(ids, (0..total).map(|i| format!("id{i:05}")).collect());
        }
        let count = catalog_window(&index, "docs", false, "note", 0, 0, None).unwrap();
        assert_eq!(count.total, total);
        assert_eq!(count.offset, 0);
        assert!(count.documents.is_empty());

        let clamped = catalog_window(&index, "docs", false, "note", usize::MAX, 10, None).unwrap();
        assert_eq!(clamped.total, total);
        assert_eq!(clamped.offset, total - 1);
        assert_eq!(clamped.documents.len(), 1);
        assert_eq!(clamped.documents[0].id, "id09999");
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

    /// A quote is the stored bytes of the match, not the tokenizer's
    /// normalized lemma, whatever normalization did to the text around and
    /// inside the match: stripped diacritics, an expanded ligature, a
    /// compatibility ligature, a dropped combining mark, a non-Latin word, a
    /// prefix of a longer word and a match that spans several tokens.
    #[test]
    fn test_quotes_are_the_stored_bytes_after_any_normalization() {
        let temp_dir = tempfile::tempdir().unwrap();
        let index = open_index(temp_dir.path()).unwrap();
        let config = test_indexer_config();

        let documents = vec![
            make_document(
                "diacritics",
                "resume.pdf",
                "Résumé déjà vu: le café arrive.",
                "col1",
            ),
            make_document(
                "ligature",
                "oeuvre.pdf",
                "L'Œuvre complète, une œuvre mineure.",
                "col1",
            ),
            make_document(
                "compatibility",
                "ligature.pdf",
                "The ﬁnding is ﬂowing.",
                "col1",
            ),
            make_document(
                "combining",
                "combining.pdf",
                "Le cafe\u{301} est bon.",
                "col1",
            ),
            make_document(
                "non_latin",
                "tokyo.pdf",
                "東京の報告書にはneedleが含まれる",
                "col1",
            ),
            make_document(
                "multi_token",
                "phrase.pdf",
                "the state-of-the-art system works",
                "col1",
            ),
        ];
        index_documents_batch(&index, &config, documents).unwrap();

        let quote = |document_id: &str, query: &str| {
            let results = search(&index, "col1", query);
            let hit = results
                .hits
                .iter()
                .find(|hit| hit.document_id == document_id)
                .unwrap_or_else(|| panic!("{document_id} never matched {query:?}"));
            let excerpt = hit
                .excerpt
                .as_ref()
                .unwrap_or_else(|| panic!("{document_id} matched only by name"));
            excerpt.quote.clone()
        };

        // A word whose lemma lost its diacritics quotes the stored bytes.
        let diacritics = quote("diacritics", "café");
        assert_eq!(diacritics.text, "café");
        assert_eq!(diacritics.end_byte - diacritics.start_byte, "café".len());

        // `Œ` normalizes to two normalized characters: the quote is the one
        // stored character those bytes came from.
        let ligature = quote("ligature", "œuvre");
        assert_eq!(ligature.text, "Œuvre");
        let prefix = quote("ligature", "œuv");
        assert_eq!(prefix.text, "Œuv");

        // A compatibility ligature decomposes into two letters; the quote is
        // still the ligature character the text stores.
        let compatibility = quote("compatibility", "find");
        assert_eq!(compatibility.text, "ﬁnd");

        // A combining mark normalization drops is not invented back into the
        // quote: the quote is the bytes of the normalized match.
        let combining = quote("combining", "café");
        assert_eq!(combining.text, "cafe");
        assert_eq!(combining.start_byte, 3);
        assert_eq!(combining.end_byte, 7);

        // A non-Latin word is quoted whole, in its own bytes.
        let non_latin = quote("non_latin", "東京");
        assert_eq!(non_latin.text, "東京");
        assert_eq!(non_latin.end_byte - non_latin.start_byte, 6);

        // A query that milli matches across several tokens quotes the stored
        // span of those tokens, separators included.
        let multi_token = quote("multi_token", "\"state of the art\"");
        assert_eq!(multi_token.text, "state-of-the-art");
    }

    /// Every quote is an exact slice of its document's stored text, at
    /// character boundaries, and inside the excerpt that reports it.
    #[test]
    fn test_every_quote_is_an_exact_slice_of_its_own_text() {
        let temp_dir = tempfile::tempdir().unwrap();
        let index = open_index(temp_dir.path()).unwrap();
        let config = test_indexer_config();

        let content = "Résumé déjà vu: le café de l'Œuvre, ﬁnalement, à Tokyo et 東京. \
                       Another café and one œuvre later.";
        let document = make_document("doc1", "unicode.pdf", content, "col1");
        index_documents_batch(&index, &config, vec![document]).unwrap();

        for query in [
            "café",
            "caf",
            "déjà",
            "œuvre",
            "ŒUVRE",
            "finalement",
            "東京",
            "Résumé",
        ] {
            let results = search(&index, "col1", query);
            let Some(hit) = results.hits.first() else {
                panic!("{query:?} never matched");
            };
            let excerpt = hit.excerpt.as_ref().expect("the body matched");
            assert_eq!(
                excerpt.quote.text,
                content[excerpt.quote.start_byte..excerpt.quote.end_byte],
                "{query:?}"
            );
            assert!(
                content.is_char_boundary(excerpt.quote.start_byte)
                    && content.is_char_boundary(excerpt.quote.end_byte),
                "{query:?} quotes whole characters"
            );
            assert!(
                excerpt.start_byte <= excerpt.quote.start_byte
                    && excerpt.quote.end_byte <= excerpt.end_byte,
                "{query:?}: the quote is inside its excerpt"
            );
            assert!(
                excerpt.end_byte - excerpt.start_byte <= EXCERPT_BYTES,
                "{query:?}: the excerpt stays bounded"
            );
            assert_eq!(excerpt.text, content[excerpt.start_byte..excerpt.end_byte]);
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
            extraction_index_coverage(&index, "col1", "doc1", "test-revision").unwrap(),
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
            extraction_index_coverage(&index, "col1", "doc1", "test-revision").unwrap(),
            Some(false)
        );
        assert_eq!(
            extraction_index_coverage(&index, "col1", "missing", "test-revision").unwrap(),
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
