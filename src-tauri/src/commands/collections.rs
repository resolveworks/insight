//! Collection commands: listing, creation, deletion, sharing and import.
//!
//! Collection identity and metadata come from iroh; the sidebar's visible
//! document counts come from the local search catalog.

use serde::Serialize;
use tauri::State;

use super::CollectionId;
use crate::core::search;
use crate::core::storage::CollectionSharingStatus;
use crate::core::{AppState, CollectionInfo};
use crate::error::{CommandResult, ResultExt};

/// Event payload for a collection's sharing status or the device network.
///
/// Carries only the namespace whose sharing state changed; `None` means the
/// device's network reachability changed. Listeners re-read the status.
#[derive(Debug, Clone, Serialize)]
pub struct SharingStatusChanged {
    pub namespace: Option<String>,
}

/// Get every collection with its visible document count.
///
/// Counts reflect the catalog, including unnamed members but not trash.
#[tauri::command]
pub async fn get_collections(state: State<'_, AppState>) -> CommandResult<Vec<CollectionInfo>> {
    let collections: Vec<_> = state
        .storage
        .read()
        .await
        .list_collections()
        .await
        .storage_err()?
        .into_iter()
        .map(|(id, metadata)| (id.to_string(), metadata))
        .collect();
    let counts =
        search::catalog_counts(&state.search, collections.iter().map(|(id, _)| id.as_str()))
            .internal_err()?;

    Ok(collections
        .into_iter()
        .zip(counts)
        .map(|((id, metadata), document_count)| {
            let (name, created_at) = match metadata {
                Some(metadata) => (Some(metadata.name), Some(metadata.created_at)),
                None => (None, None),
            };
            CollectionInfo {
                id,
                name,
                document_count,
                created_at,
            }
        })
        .collect())
}

/// Create a new collection.
#[tauri::command]
pub async fn create_collection(
    name: String,
    state: State<'_, AppState>,
) -> CommandResult<CollectionInfo> {
    tracing::info!("Creating collection: {}", name);

    let (namespace_id, metadata) = {
        let storage = state.storage.read().await;
        storage.create_collection(&name).await.storage_err()?
    };

    // Watch the new collection for peer changes before any import lands in it.
    state.watch_namespace(namespace_id).await.internal_err()?;

    Ok(CollectionInfo {
        id: namespace_id.to_string(),
        name: Some(metadata.name),
        document_count: 0,
        created_at: Some(metadata.created_at),
    })
}

/// Delete a collection, its conversations and its search index entries.
#[tauri::command]
pub async fn delete_collection(
    collection_id: CollectionId,
    state: State<'_, AppState>,
) -> CommandResult<()> {
    let namespace_id = collection_id.namespace();
    state.delete_collection(namespace_id).await.storage_err()
}

/// Read a collection's current sharing status.
#[tauri::command]
pub async fn get_collection_sharing_status(
    collection_id: CollectionId,
    state: State<'_, AppState>,
) -> CommandResult<CollectionSharingStatus> {
    let namespace_id = collection_id.namespace();
    let storage = state.storage.read().await;

    storage
        .collection_sharing_status(namespace_id)
        .await
        .storage_err()
}

/// Create a collaboration ticket for a collection.
///
/// The ticket grants write access; the recipient can import the collection
/// with `import_collection` and then add, change and trash its documents.
#[tauri::command]
pub async fn share_collection(
    collection_id: CollectionId,
    state: State<'_, AppState>,
) -> CommandResult<String> {
    let namespace_id = collection_id.namespace();
    tracing::info!("Sharing collection {} for collaboration", namespace_id);

    let storage = state.storage.read().await;

    storage.share_collection(namespace_id).await.storage_err()
}

/// Import a collection from a share ticket.
///
/// The ticket is obtained from someone who called `share_collection`. The
/// collection is registered and syncing starts immediately; its metadata and
/// documents arrive as peers become reachable.
#[tauri::command]
pub async fn import_collection(
    ticket: String,
    state: State<'_, AppState>,
) -> CommandResult<String> {
    tracing::info!("Importing collection from ticket");

    let namespace_id = state.import_collection(&ticket).await.storage_err()?;

    Ok(namespace_id.to_string())
}
