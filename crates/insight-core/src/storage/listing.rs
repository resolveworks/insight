//! What a listing needs, and nothing more.
//!
//! A collection is expected to hold tens of thousands of documents, so a
//! listing may not read every document's records on every call. The collection
//! already keeps two lightweight entries per document — a `doc/` membership
//! record and a `selection/` record — and both are immutable blobs addressed by
//! content hash. This module keeps one row per document in memory, keyed by the
//! hashes of the entries that produced it:
//!
//! * a read starts by streaming those lightweight entries and comparing their
//!   content hashes with the rows, which is what makes a warm listing of a
//!   large collection cost one entry scan and no record reads;
//! * only an entry whose hash changed, or whose content has not arrived yet, is
//!   read and parsed;
//! * the rows carry the display order, so a page — however deep — is a bounded
//!   walk of an ordered set rather than a selection over the collection, and
//!   the collection's totals are exact without counting a page's worth of
//!   candidates.
//!
//! The rows are memory, not storage: nothing here survives a restart, and
//! losing them only costs reading small records again. They never hold content
//! text or image bytes — a listing reads neither — and they are dropped with
//! the collection they describe.

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex};

use anyhow::Result;
use iroh_blobs::Hash;
use iroh_docs::store::Query;
use iroh_docs::NamespaceId;

use super::records::{
    doc_key, document_id_from_key, selection_key, DocumentHead, DocumentRecord, ResultState,
    SelectionRecord, DOC_PREFIX, SELECTION_PREFIX,
};
use super::{CollectionCounts, Storage};

/// One bounded page of a collection's documents, ordered by display name.
#[derive(Debug, Clone, Default)]
pub struct DocumentHeadPage {
    /// Documents matching the listing's filter, before pagination.
    pub total: usize,
    /// The requested page, in display order.
    pub heads: Vec<DocumentHead>,
}

/// A document's place in the display order: fully named documents first, in
/// case-insensitive name order, then documents whose membership content has
/// not arrived, ordered by id.
///
/// The id is part of the key so that two documents sharing a name keep a stable
/// order and neither hides the other.
type OrderKey = (u8, String, String);

/// One document as the collection's lightweight entries describe it.
#[derive(Debug, Clone, Default)]
struct Row {
    /// Content hash of the document's `doc/` entry.
    membership_hash: Option<Hash>,
    /// The parsed membership record, `None` while its content is not local.
    membership: Option<DocumentRecord>,
    /// Content hash of the document's `selection/` entry.
    selection_hash: Option<Hash>,
    /// The parsed selection, `None` while its content is not local.
    selection: Option<SelectionRecord>,
    /// This document's place in the display order.
    order: Option<OrderKey>,
}

impl Row {
    /// The order key for a document with the given id and membership.
    fn order_key(document_id: &str, record: Option<&DocumentRecord>) -> OrderKey {
        match record {
            Some(record) => (0, record.name.to_lowercase(), document_id.to_string()),
            None => (1, String::new(), document_id.to_string()),
        }
    }

    /// Whether the listing shows this document when trash is hidden.
    ///
    /// A document whose membership content has not arrived is visible: its
    /// entry is durable, so the collection knows the document, and hiding it
    /// would make a known document disappear.
    fn visible(&self) -> bool {
        self.membership
            .as_ref()
            .is_none_or(DocumentRecord::is_active)
    }

    /// This document as a reader sees it.
    fn head(&self, document_id: &str) -> DocumentHead {
        DocumentHead {
            id: document_id.to_string(),
            membership_revision: self.membership_hash.map(|hash| hash.to_hex()),
            record: self.membership.clone(),
            result: match (self.selection_hash, &self.selection) {
                (None, _) => ResultState::Pending,
                (Some(hash), None) => ResultState::Unknown {
                    revision: hash.to_hex(),
                },
                (Some(_), Some(selection)) => ResultState::Ready {
                    revision: selection.root.clone(),
                    mime: selection.mime.clone(),
                },
            },
        }
    }
}

/// One collection's rows, keyed by document id.
#[derive(Debug, Default)]
pub(super) struct Rows {
    documents: HashMap<String, Row>,
    /// The display order, maintained alongside the rows.
    order: BTreeSet<OrderKey>,
}

impl Rows {
    /// Whether the document's membership record has to be read again.
    ///
    /// A record whose content is still missing is always read again, even
    /// though its entry hash has not changed: the entry is the same but its
    /// content is only now arriving.
    fn needs_membership(&self, document_id: &str, hash: Hash) -> bool {
        match self.documents.get(document_id) {
            Some(row) => row.membership_hash != Some(hash) || row.membership.is_none(),
            None => true,
        }
    }

    /// Whether the document's selection record has to be read again.
    fn needs_selection(&self, document_id: &str, hash: Hash) -> bool {
        match self.documents.get(document_id) {
            Some(row) => row.selection_hash != Some(hash) || row.selection.is_none(),
            None => true,
        }
    }

    /// Set a document's membership entry and the record read from it.
    fn set_membership(&mut self, document_id: &str, hash: Hash, record: Option<DocumentRecord>) {
        let Rows {
            documents, order, ..
        } = self;
        let row = documents.entry(document_id.to_string()).or_default();
        row.membership_hash = Some(hash);
        row.membership = record;
        let key = Row::order_key(document_id, row.membership.as_ref());
        if row.order.as_ref() != Some(&key) {
            if let Some(previous) = row.order.replace(key.clone()) {
                order.remove(&previous);
            }
            order.insert(key);
        }
    }

    /// Set a document's selection entry and the record read from it.
    fn set_selection(&mut self, document_id: &str, hash: Hash, record: Option<SelectionRecord>) {
        if let Some(row) = self.documents.get_mut(document_id) {
            row.selection_hash = Some(hash);
            row.selection = record;
        }
    }

    /// Record that the collection has no selection for the document.
    fn clear_selection(&mut self, document_id: &str) {
        if let Some(row) = self.documents.get_mut(document_id) {
            row.selection_hash = None;
            row.selection = None;
        }
    }

    /// Forget a document the collection no longer records.
    fn remove(&mut self, document_id: &str) {
        if let Some(row) = self.documents.remove(document_id) {
            if let Some(key) = row.order {
                self.order.remove(&key);
            }
        }
    }

    /// Forget everything: the collection is gone.
    fn clear(&mut self) {
        self.documents.clear();
        self.order.clear();
    }

    /// The number of documents matching the listing's filter.
    fn total(&self, include_trashed: bool) -> usize {
        if include_trashed {
            return self.documents.len();
        }
        self.documents.values().filter(|row| row.visible()).count()
    }

    /// Visible documents.
    fn counts(&self) -> CollectionCounts {
        CollectionCounts {
            documents: self.total(false),
        }
    }

    /// One page of the display order, without materializing the order.
    fn page(&self, include_trashed: bool, offset: usize, limit: usize) -> Vec<DocumentHead> {
        let mut heads = Vec::with_capacity(limit.min(self.documents.len()));
        if limit == 0 {
            return heads;
        }
        let mut skipped = 0;
        for (_, _, document_id) in &self.order {
            let Some(row) = self.documents.get(document_id) else {
                continue;
            };
            if !include_trashed && !row.visible() {
                continue;
            }
            if skipped < offset {
                skipped += 1;
                continue;
            }
            heads.push(row.head(document_id));
            if heads.len() == limit {
                break;
            }
        }
        heads
    }

    /// Every document, ordered by id.
    fn heads(&self) -> Vec<DocumentHead> {
        let mut rows: Vec<(&String, &Row)> = self.documents.iter().collect();
        rows.sort_unstable_by_key(|(document_id, _)| *document_id);
        rows.into_iter()
            .map(|(document_id, row)| row.head(document_id))
            .collect()
    }

    /// One document as the rows describe it, when they describe it.
    fn head(&self, document_id: &str) -> Option<DocumentHead> {
        self.documents
            .get(document_id)
            .map(|row| row.head(document_id))
    }
}

/// Each collection's rows, created by the first read and dropped with the
/// collection.
#[derive(Debug, Default)]
pub(super) struct Projections {
    collections: Mutex<HashMap<NamespaceId, Arc<CollectionRows>>>,
}

impl Projections {
    /// The rows for one collection, created on first use.
    pub(super) fn collection(&self, namespace_id: NamespaceId) -> Arc<CollectionRows> {
        self.collections
            .lock()
            .expect("projection lock poisoned")
            .entry(namespace_id)
            .or_default()
            .clone()
    }

    /// Drop one collection's rows.
    pub(super) fn forget(&self, namespace_id: NamespaceId) {
        self.collections
            .lock()
            .expect("projection lock poisoned")
            .remove(&namespace_id);
    }
}

/// One collection's rows behind their own lock.
///
/// Per collection rather than global: verifying one collection's entries never
/// makes a read of another wait.
#[derive(Debug, Default)]
pub(super) struct CollectionRows {
    rows: tokio::sync::Mutex<Rows>,
}

impl CollectionRows {
    /// Lock the rows for one read or one verification pass.
    pub(super) async fn lock(&self) -> tokio::sync::MutexGuard<'_, Rows> {
        self.rows.lock().await
    }
}

impl Storage {
    /// Every document the collection records, active and trashed.
    ///
    /// Reads the collection's small membership and selection records; it never
    /// reads content text or image bytes. Records already parsed are served
    /// from the collection's rows, so a repeat scan reads only the records
    /// whose entries changed.
    pub async fn document_heads(&self, namespace_id: NamespaceId) -> Result<Vec<DocumentHead>> {
        let projection = self.projections.collection(namespace_id);
        self.verify_collection(namespace_id, &projection).await?;
        let heads = projection.lock().await.heads();
        Ok(heads)
    }

    /// One document's head, or `None` when the collection does not record it.
    pub async fn document_head(
        &self,
        namespace_id: NamespaceId,
        document_id: &str,
    ) -> Result<Option<DocumentHead>> {
        let Some(doc) = self.open_collection(namespace_id).await? else {
            return Ok(None);
        };
        let head = self.head_locked(namespace_id, &doc, document_id).await?;
        doc.close().await?;
        Ok(head)
    }

    /// Whether a revision is still selected, active and complete after index reconciliation.
    ///
    /// Serialize only this check with local publication, selection, trash and
    /// collection deletion, not the index transaction. Peer sync bypasses the
    /// lock, and Iroh cannot query these two exact keys in one bounded snapshot.
    pub(crate) async fn is_active_revision_complete(
        &self,
        namespace_id: NamespaceId,
        document_id: &str,
        revision: &str,
    ) -> Result<bool> {
        let _mutation = self.mutations.lock().await;
        let selected = self
            .document_head(namespace_id, document_id)
            .await?
            .is_some_and(|head| {
                head.is_active()
                    && matches!(head.result, ResultState::Ready { revision: root, .. } if root == revision)
            });
        Ok(selected && self.artifact_complete(revision).await?)
    }

    /// The heads of several documents, in one replica open.
    ///
    /// A sync burst touches many documents at once; reading their records
    /// together keeps the burst from costing one replica open per document,
    /// and each document's entry is still checked against its row before the
    /// row is served.
    pub async fn document_heads_for(
        &self,
        namespace_id: NamespaceId,
        document_ids: &[String],
    ) -> Result<Vec<DocumentHead>> {
        let Some(doc) = self.open_collection(namespace_id).await? else {
            return Ok(Vec::new());
        };
        let mut heads = Vec::with_capacity(document_ids.len());
        for document_id in document_ids {
            if let Some(head) = self.head_locked(namespace_id, &doc, document_id).await? {
                heads.push(head);
            }
        }
        doc.close().await?;
        Ok(heads)
    }

    /// One document's head on an already-open replica.
    ///
    /// The document's current entries are read every time, so a reader can
    /// never be served a membership or selection that has been replaced; only
    /// the bodies behind unchanged entries are reused.
    pub(super) async fn head_locked(
        &self,
        namespace_id: NamespaceId,
        doc: &iroh_docs::api::Doc,
        document_id: &str,
    ) -> Result<Option<DocumentHead>> {
        let doc_entry = doc
            .get_one(Query::single_latest_per_key().key_exact(doc_key(document_id).as_bytes()))
            .await?;
        let Some(doc_entry) = doc_entry else {
            self.projections
                .collection(namespace_id)
                .lock()
                .await
                .remove(document_id);
            return Ok(None);
        };
        let selection_entry = doc
            .get_one(
                Query::single_latest_per_key().key_exact(selection_key(document_id).as_bytes()),
            )
            .await?;

        let projection = self.projections.collection(namespace_id);
        let mut rows = projection.lock().await;

        let membership_hash = doc_entry.content_hash();
        if rows.needs_membership(document_id, membership_hash) {
            let record = self.read_document_record(membership_hash).await?;
            rows.set_membership(document_id, membership_hash, record);
        }

        match &selection_entry {
            Some(entry) => {
                let selection_hash = entry.content_hash();
                if rows.needs_selection(document_id, selection_hash) {
                    let record = self.read_selection_record(selection_hash).await?;
                    rows.set_selection(document_id, selection_hash, record);
                }
            }
            None => rows.clear_selection(document_id),
        }

        Ok(rows.head(document_id))
    }

    /// One bounded page of a collection's documents, ordered by display name.
    ///
    /// The page is built from the collection's lightweight entries only: no
    /// content text and no image bytes are read, and a document whose entries
    /// have not changed since the last read costs no record read at all.
    /// Selection walks the collection's display order held by its rows, so a
    /// deep page allocates nothing proportional to its offset.
    ///
    /// A document whose membership record has not arrived yet is listed: its
    /// entry is durable, the collection knows the document, and a reader shows
    /// it waiting for content. It has no membership to filter on, so it is
    /// included in the active listing.
    pub async fn document_page(
        &self,
        namespace_id: NamespaceId,
        include_trashed: bool,
        offset: usize,
        limit: usize,
    ) -> Result<DocumentHeadPage> {
        let projection = self.projections.collection(namespace_id);
        self.verify_collection(namespace_id, &projection).await?;
        let rows = projection.lock().await;
        Ok(DocumentHeadPage {
            total: rows.total(include_trashed),
            heads: rows.page(include_trashed, offset, limit),
        })
    }

    /// What a collection's summary needs: its visible members.
    ///
    /// Served from the collection's rows after one verification of its
    /// entries, so a refreshed summary costs an entry scan rather than a parse
    /// of every membership and selection record.
    pub async fn collection_counts(&self, namespace_id: NamespaceId) -> Result<CollectionCounts> {
        let projection = self.projections.collection(namespace_id);
        self.verify_collection(namespace_id, &projection).await?;
        let counts = projection.lock().await.counts();
        Ok(counts)
    }

    /// Bring one collection's rows up to date with its entries.
    ///
    /// The collection's lightweight entries are the authority: each `doc/` and
    /// `selection/` entry is compared with the hash its row was built from, and
    /// only a changed entry — or one whose content was still missing — has its
    /// body read. A row this pass does not see belongs to an entry that is
    /// gone, so it is dropped.
    async fn verify_collection(
        &self,
        namespace_id: NamespaceId,
        projection: &CollectionRows,
    ) -> Result<()> {
        let Some(doc) = self.open_collection(namespace_id).await? else {
            // The collection is gone, so nothing it recorded can still be
            // true of it.
            projection.lock().await.clear();
            self.projections.forget(namespace_id);
            return Ok(());
        };

        let mut rows = projection.lock().await;
        let memberships = entry_hashes(&doc, DOC_PREFIX).await?;
        let selections = entry_hashes(&doc, SELECTION_PREFIX).await?;
        let removed: Vec<_> = rows
            .documents
            .keys()
            .filter(|id| !memberships.contains_key(*id))
            .cloned()
            .collect();
        for id in removed {
            rows.remove(&id);
        }
        for (id, hash) in memberships {
            if rows.needs_membership(&id, hash) {
                let record = self.read_document_record(hash).await?;
                rows.set_membership(&id, hash, record);
            }
            match selections.get(&id).copied() {
                Some(hash) if rows.needs_selection(&id, hash) => {
                    let selection = self.read_selection_record(hash).await?;
                    rows.set_selection(&id, hash, selection);
                }
                None => rows.clear_selection(&id),
                Some(_) => {}
            }
        }
        drop(rows);
        doc.close().await?;
        Ok(())
    }
}

/// The current lightweight entry hashes, not a second source of truth.
async fn entry_hashes(doc: &iroh_docs::api::Doc, prefix: &str) -> Result<HashMap<String, Hash>> {
    use futures::StreamExt;
    let stream = doc
        .get_many(Query::single_latest_per_key().key_prefix(prefix))
        .await?;
    tokio::pin!(stream);
    let mut entries = HashMap::new();
    while let Some(entry) = stream.next().await {
        let entry = entry?;
        let key = std::str::from_utf8(entry.key())?;
        if let Some(id) = document_id_from_key(key) {
            entries.insert(id.to_string(), entry.content_hash());
        }
    }
    Ok(entries)
}
