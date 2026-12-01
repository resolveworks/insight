//! Collection commands: listing, creation, deletion, sharing and import.
//!
//! A collection is one iroh-docs namespace; the boundary exposes core's
//! [`CollectionInfo`], whose counts come from the collection's lightweight
//! membership and result records. Listing never reads an evidence body or an
//! image.

use serde::Serialize;
use tauri::State;

use super::CollectionId;
use crate::core::storage::{CollectionSharingStatus, DocumentHead, ResultState};
use crate::core::{sum_unit_counts, AppState, CollectionInfo};
use crate::error::{CommandResult, ResultExt};

/// Event payload for a collection's sharing status or the device network.
///
/// Carries only the namespace whose sharing state changed; `None` means the
/// device's network reachability changed. Listeners re-read the status.
#[derive(Debug, Clone, Serialize)]
pub struct SharingStatusChanged {
    pub namespace: Option<String>,
}

/// Get every collection with its active document count and total units.
///
/// Counts are read from the lightweight heads: a document whose membership
/// record has not downloaded is not counted as active, and only documents that
/// publish units contribute to `total_units`.
#[tauri::command]
pub async fn get_collections(state: State<'_, AppState>) -> CommandResult<Vec<CollectionInfo>> {
    let collections = {
        let storage = state.storage.read().await;
        storage.list_collections().await.storage_err()?
    };

    let mut result = Vec::with_capacity(collections.len());
    for (namespace_id, metadata) in collections {
        let heads = {
            let storage = state.storage.read().await;
            storage.document_heads(namespace_id).await.storage_err()?
        };
        let active: Vec<&DocumentHead> = heads.iter().filter(|head| head.is_active()).collect();
        let total_units = sum_unit_counts(active.iter().map(|head| units_of(head)));
        let (name, created_at) = match metadata {
            Some(metadata) => (Some(metadata.name), Some(metadata.created_at)),
            None => (None, None),
        };
        result.push(CollectionInfo {
            id: namespace_id.to_string(),
            name,
            document_count: active.len(),
            total_units,
            created_at,
        });
    }

    Ok(result)
}

/// The unit count an active document reports, when its result names units.
fn units_of(head: &DocumentHead) -> Option<usize> {
    match &head.result {
        ResultState::Ready { units, .. } => units.map(|units| units.total as usize),
        _ => None,
    }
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
        total_units: None,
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
