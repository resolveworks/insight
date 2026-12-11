//! Temporary rebuild for the pre-catalog schema. Remove this module when
//! merging the catalog worker's implementation in `workers.rs`.

use super::{reconcile_document, Prepared, INDEX_BATCH};
use crate::pipeline::IndexJob;
use crate::search::IndexWorkerHandle;
use crate::storage::Storage;
use tokio::sync::RwLock;

/// Repopulate a cleared index using ordinary per-document preparation.
pub(in crate::pipeline) async fn rebuild_documents(
    storage: &RwLock<Storage>,
    index_worker: &IndexWorkerHandle,
) -> anyhow::Result<()> {
    let collections = storage.read().await.list_collections().await?;
    for (namespace_id, _) in collections {
        let heads = storage.read().await.document_heads(namespace_id).await?;
        let mut documents = Vec::new();
        for head in heads {
            let job = IndexJob {
                namespace_id,
                document_id: head.id,
            };
            if let Prepared::Upsert(document) =
                reconcile_document(storage, index_worker, &job).await?
            {
                documents.push(document);
                if documents.len() == INDEX_BATCH {
                    index_worker
                        .index_documents(std::mem::take(&mut documents))
                        .await?;
                }
            }
        }
        if !documents.is_empty() {
            index_worker.index_documents(documents).await?;
        }
    }
    Ok(())
}
