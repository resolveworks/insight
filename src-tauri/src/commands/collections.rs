//! Collection commands: list, create, share, join and remove.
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

/// Remove a collection from this device and delete its local conversations and index entries.
#[tauri::command]
pub async fn remove_collection(
    collection_id: CollectionId,
    state: State<'_, AppState>,
) -> CommandResult<()> {
    let namespace_id = collection_id.namespace();
    state.remove_collection(namespace_id).await.storage_err()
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

/// Create an invitation granting read and write access to this collection.
#[tauri::command]
pub async fn share_collection(
    collection_id: CollectionId,
    state: State<'_, AppState>,
) -> CommandResult<String> {
    let namespace_id = collection_id.namespace();
    tracing::info!("Creating invitation for collection {}", namespace_id);

    let storage = state.storage.read().await;

    storage.share_collection(namespace_id).await.storage_err()
}

/// Join a collection using an invitation from [`share_collection`].
/// Returns the collection ID when sync starts, before all documents arrive.
#[tauri::command]
pub async fn join_collection(
    invitation: String,
    state: State<'_, AppState>,
) -> CommandResult<String> {
    tracing::info!("Joining collection from invitation");

    let namespace_id = state.join_collection(&invitation).await.storage_err()?;

    Ok(namespace_id.to_string())
}
