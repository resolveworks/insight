//! Authoritative membership and selection reads. Browsing, ordering and
//! counting documents belong to the local search catalog.

use anyhow::Result;
use futures::{stream, StreamExt};
use iroh_blobs::Hash;
use iroh_docs::{api::Doc, store::Query, NamespaceId};

use super::{doc_key, DocumentHead, Storage, READ_AHEAD};

impl Storage {
    /// One document's head, or `None` when the collection does not record it.
    pub async fn document_head(
        &self,
        namespace: NamespaceId,
        document_id: &str,
    ) -> Result<Option<DocumentHead>> {
        let Some(doc) = self.open_collection(namespace).await? else {
            return Ok(None);
        };
        let head = self.head_on(&doc, document_id).await;
        doc.close().await?;
        head
    }

    /// Re-read the specified winning heads using a shared replica handle.
    pub(crate) async fn document_heads_for(
        &self,
        namespace: NamespaceId,
        document_ids: &[&str],
    ) -> Result<Vec<Result<Option<DocumentHead>>>> {
        let Some(doc) = self.open_collection(namespace).await? else {
            return Ok(document_ids.iter().map(|_| Ok(None)).collect());
        };
        let heads = stream::iter(0..document_ids.len())
            .map(|i| self.head_on(&doc, document_ids[i]))
            .buffered(READ_AHEAD)
            .collect()
            .await;
        doc.close().await?;
        Ok(heads)
    }

    async fn head_on(&self, doc: &Doc, id: &str) -> Result<Option<DocumentHead>> {
        let Some(membership) = entry_hash(doc, doc_key(id)).await? else {
            return Ok(None);
        };
        let (selection, selection_hash) = self.selection_record_on(doc, id).await?;
        let record = self.read_record(membership).await?;
        Ok(Some(DocumentHead {
            id: id.to_owned(),
            membership_hash: record.as_ref().map(|_| membership),
            selection_hash,
            record,
            selection,
        }))
    }
}

pub(super) async fn entry_hash(doc: &Doc, key: String) -> Result<Option<Hash>> {
    Ok(doc
        .get_one(Query::single_latest_per_key().key_exact(key))
        .await?
        .map(|entry| entry.content_hash()))
}
