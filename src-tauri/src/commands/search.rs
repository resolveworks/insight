//! Device-local search index maintenance.

use tauri::State;

use crate::core::AppState;
use crate::error::CommandResult;

/// Rebuild the local search index for all collections and return its outcome.
#[tauri::command]
pub async fn rebuild_search_index(state: State<'_, AppState>) -> CommandResult<()> {
    Ok(state.rebuild_search_index().await?)
}
