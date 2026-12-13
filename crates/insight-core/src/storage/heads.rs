//! Authoritative membership and selection reads. Only a rebuild needs every
//! head; browsing, ordering and counting documents belong to the milli catalog.

use std::collections::HashMap;

use anyhow::{Context, Result};
use futures::{stream, StreamExt, TryStreamExt};
use iroh_blobs::Hash;
use iroh_docs::{api::Doc, store::Query, NamespaceId};

use super::{
    doc_key, selection_key, DocumentHead, ResultState, Storage, DOC_PREFIX, READ_AHEAD,
    SELECTION_PREFIX,
};

impl Storage {
    /// All current members in ID order, including trashed and unnamed ones.
    /// Scan both key ranges once, without fetching evidence or opening a
    /// replica per member. Selections without a membership are not documents.
    pub async fn document_heads(&self, namespace: NamespaceId) -> Result<Vec<DocumentHead>> {
        let Some(doc) = self.open_collection(namespace).await? else {
            return Ok(Vec::new());
        };
        let entries = async {
            let members: Vec<_> = entry_hashes(&doc, DOC_PREFIX).await?;
            let selections: HashMap<_, _> = entry_hashes(&doc, SELECTION_PREFIX).await?;
            Ok::<_, anyhow::Error>((members, selections))
        }
        .await;
        doc.close().await?;
        let (members, mut selections) = entries?;
        stream::iter(members)
            .map(|(id, membership)| {
                let selection = selections.remove(&id);
                self.read_head(id, membership, selection)
            })
            .buffered(READ_AHEAD)
            .try_collect()
            .await
    }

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

    pub(super) async fn head_on(&self, doc: &Doc, id: &str) -> Result<Option<DocumentHead>> {
        let Some(membership) = entry_hash(doc, doc_key(id)).await? else {
            return Ok(None);
        };
        let selection = entry_hash(doc, selection_key(id)).await?;
        self.read_head(id.to_owned(), membership, selection)
            .await
            .map(Some)
    }

    async fn read_head(
        &self,
        id: String,
        membership: Hash,
        selection: Option<Hash>,
    ) -> Result<DocumentHead> {
        let record = self.read_document_record(membership).await?;
        let result = match selection {
            None => ResultState::Pending,
            Some(hash) => match self.read_selection_record(hash).await? {
                Some(selection) => ResultState::Ready {
                    revision: selection.root,
                    mime: selection.mime,
                },
                None => ResultState::Unknown {
                    revision: hash.to_hex(),
                },
            },
        };
        Ok(DocumentHead { id, record, result })
    }
}

pub(super) async fn entry_hash(doc: &Doc, key: String) -> Result<Option<Hash>> {
    Ok(doc
        .get_one(Query::single_latest_per_key().key_exact(key))
        .await?
        .map(|entry| entry.content_hash()))
}

async fn entry_hashes<T: Default + Extend<(String, Hash)>>(doc: &Doc, prefix: &str) -> Result<T> {
    doc.get_many(Query::single_latest_per_key().key_prefix(prefix))
        .await?
        .map(|entry| {
            let entry = entry?;
            let key = std::str::from_utf8(entry.key())?;
            let id = key.strip_prefix(prefix).context("unexpected record key")?;
            Ok((id.to_owned(), entry.content_hash()))
        })
        .try_collect()
        .await
}
