//! Document listing, canonical extraction, figure, original and import commands.
//!
//! The desktop reader opens an active document's selected extraction or the
//! exact retained root a citation names. Rust checks the collection, source,
//! root and UTF-8 byte ranges before returning canonical Markdown.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Serialize;
use tauri::ipc::Response;
use tauri::{Manager, State};
use tauri_plugin_opener::OpenerExt;

use iroh_docs::NamespaceId;

use super::CollectionId;
use crate::core::extraction::supported_extensions;
use crate::core::ocr::{OcrPreferences, OcrPreferencesError};
use crate::core::pipeline::{BatchAction, BatchPreview, BatchReport, FailedFile};
use crate::core::search::{self, CatalogWindow};
use crate::core::storage::ExtractionVersion;
use crate::core::{
    AppState, DocumentExtraction, DocumentSummary, ExtractionRange, PipelineProgress,
};
use crate::error::{CommandError, CommandResult, ResultExt};

/// Largest page a single `get_documents` call returns.
pub const MAX_DOCUMENT_PAGE: usize = 200;

/// How long a staged copy of an original is kept for the OS viewer.
const STAGED_ORIGINAL_TTL: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// Event payload for a collection whose document listing may have changed.
///
/// Carries only the identity: listeners refresh the document catalog.
#[derive(Debug, Clone, Serialize)]
pub struct CollectionInvalidated {
    pub collection_id: String,
}

// =============================================================================
// Listing and summaries
// =============================================================================

/// One alphabetic window of the local document catalog, filtered by filename.
///
/// A matching anchor starts the window at that document's current rank.
/// Listing reads no document data from storage; only the collection's local
/// existence is checked there.
#[tauri::command]
pub async fn get_documents(
    collection_id: CollectionId,
    include_trashed: bool,
    query: String,
    offset: usize,
    limit: usize,
    anchor_document_id: Option<String>,
    state: State<'_, AppState>,
) -> CommandResult<CatalogWindow> {
    let namespace = require_collection(&state, collection_id).await?;
    search::catalog_window(
        &state.search,
        &namespace.to_string(),
        include_trashed,
        &query,
        offset,
        limit.min(MAX_DOCUMENT_PAGE),
        anchor_document_id.as_deref(),
    )
    .internal_err()
}

/// All source IDs matching the filename query and trash view, without paging.
#[tauri::command]
pub async fn get_matching_document_ids(
    collection_id: CollectionId,
    include_trashed: bool,
    query: String,
    state: State<'_, AppState>,
) -> CommandResult<Vec<String>> {
    let namespace = require_collection(&state, collection_id).await?;
    search::catalog_matching_ids(
        &state.search,
        &namespace.to_string(),
        include_trashed,
        &query,
    )
    .internal_err()
}

async fn require_collection(
    state: &AppState,
    collection_id: CollectionId,
) -> CommandResult<NamespaceId> {
    let namespace = collection_id.namespace();
    if !state
        .storage
        .read()
        .await
        .collection_exists(namespace)
        .await
        .storage_err()?
    {
        return Err(CommandError::collection_not_found());
    }
    Ok(namespace)
}

/// One document's summary.
///
/// A document the collection does not record is `document_not_found`; a member
/// whose content has not synced is returned with that status rather than a
/// fabricated blank name, and a trashed member is returned with its trashed
/// membership so the caller can say so.
#[tauri::command]
pub async fn get_document(
    collection_id: CollectionId,
    document_id: String,
    state: State<'_, AppState>,
) -> CommandResult<DocumentSummary> {
    state
        .research()
        .document(collection_id.namespace(), &document_id)
        .await?
        .ok_or_else(|| CommandError::document_not_found(document_id))
}

/// Complete canonical Markdown and figure handles for the desktop reader.
/// A null revision opens the current extraction, active only and without
/// ranges. A named revision can be noncurrent or trashed; all supplied ranges
/// must refer to nonempty UTF-8 slices of that exact extraction.
#[tauri::command]
pub async fn get_document_extraction(
    collection_id: CollectionId,
    document_id: String,
    revision: Option<String>,
    ranges: Vec<ExtractionRange>,
    state: State<'_, AppState>,
) -> CommandResult<DocumentExtraction> {
    Ok(state
        .research()
        .extraction(
            collection_id.namespace(),
            &document_id,
            revision.as_deref(),
            &ranges,
        )
        .await?)
}

/// List the saved runs for one document without reading their content.
#[tauri::command]
pub async fn get_extraction_history(
    collection_id: CollectionId,
    document_id: String,
    state: State<'_, AppState>,
) -> CommandResult<Vec<ExtractionVersion>> {
    Ok(state
        .storage
        .read()
        .await
        .extraction_history(collection_id.namespace(), &document_id)
        .await?)
}

// =============================================================================
// Figures
// =============================================================================

/// A figure's bytes, read from the extraction root the caller names.
///
/// The response is raw bytes: the media type comes from the figure handle in
/// the extraction, so the frontend builds the `Blob` without a base64 round
/// trip through JSON.
#[tauri::command]
pub async fn get_document_figure(
    collection_id: CollectionId,
    document_id: String,
    revision: String,
    occurrence: usize,
    state: State<'_, AppState>,
) -> CommandResult<Response> {
    let figure = state
        .research()
        .extraction_figure(
            collection_id.namespace(),
            &document_id,
            &revision,
            occurrence,
        )
        .await?;
    tracing::debug!(
        document_id = %document_id,
        occurrence,
        mime = %figure.mime,
        bytes = figure.bytes.len(),
        "Serving figure"
    );
    Ok(Response::new(figure.bytes))
}

// =============================================================================
// Original
// =============================================================================

/// Open a document's stored original in the OS default handler.
///
/// A null revision requires active membership. Naming an exact retained root
/// also allows opening an original in trash, without waiting for the entire
/// extraction to download. The bytes are streamed into a safely named staging
/// copy, not buffered in memory.
#[tauri::command]
pub async fn open_document_original<R: tauri::Runtime>(
    collection_id: CollectionId,
    document_id: String,
    revision: Option<String>,
    app: tauri::AppHandle<R>,
    state: State<'_, AppState>,
) -> CommandResult<()> {
    let original = state
        .research()
        .original(collection_id.namespace(), &document_id, revision.as_deref())
        .await?;
    let (name, len, mut original) = (original.name, original.len, original.reader);

    let path = stage_original(&app, &document_id, &name).await?;
    match stream_original(&mut original, &path, len).await {
        Ok(written) => tracing::debug!(
            document_id = %document_id,
            bytes = written,
            expected = len,
            path = %path.display(),
            "Staged original"
        ),
        Err(error) => {
            // A partially written copy is useless; drop it rather than leave
            // the OS opener a truncated file to find later.
            remove_staged(&path);
            return Err(CommandError::external(format!(
                "failed to stage the original: {error}"
            )));
        }
    }

    app.opener()
        .open_path(path.to_string_lossy().into_owned(), None::<&str>)
        .map_err(|error| {
            CommandError::external(format!(
                "failed to open original {}: {error}",
                path.display()
            ))
        })?;
    Ok(())
}

/// Stream an original's bytes into its staging copy.
async fn stream_original<R: tokio::io::AsyncRead + Unpin>(
    original: &mut R,
    path: &Path,
    expected: u64,
) -> std::io::Result<u64> {
    use tokio::io::AsyncWriteExt;

    let mut file = tokio::fs::File::create_new(path).await?;
    let written = tokio::io::copy(original, &mut file).await?;
    if written != expected {
        return Err(std::io::Error::other(format!(
            "read {written} bytes, expected {expected}"
        )));
    }
    file.flush().await?;
    Ok(written)
}

/// Remove a staged copy whose bytes could not be written completely.
fn remove_staged(path: &Path) {
    if let Some(directory) = path.parent() {
        let _ = std::fs::remove_dir_all(directory);
    }
}

/// Stage a copy of an original under the cache directory and return its path.
///
/// The copy is named after the imported basename (sanitized, extension or not)
/// inside a fresh per-call directory, so two documents with the same name and
/// two opens of the same document never collide. Staged copies are kept for the
/// external viewer and pruned when they are older than
/// [`STAGED_ORIGINAL_TTL`].
async fn stage_original<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    document_id: &str,
    name: &str,
) -> CommandResult<PathBuf> {
    let root = app
        .path()
        .app_cache_dir()
        .map_err(|error| CommandError::external(format!("no app cache directory: {error}")))?
        .join("originals");
    tokio::fs::create_dir_all(&root).await?;
    prune_staged(&root);

    let directory = root.join(format!(
        "{}-{}",
        safe_component(document_id),
        uuid::Uuid::new_v4()
    ));
    tokio::fs::create_dir(&directory).await?;
    Ok(directory.join(staged_file_name(name, document_id)))
}

/// The file name a staged original is opened under.
///
/// Treat peer-supplied names as untrusted. Keep a portable, byte-bounded
/// basename, preserving a recognized document extension without allowing a
/// peer to request an executable launcher or a Windows device name.
fn staged_file_name(name: &str, document_id: &str) -> String {
    let basename = name
        .rsplit(['/', '\\'])
        .next()
        .expect("rsplit always has a segment");
    let cleaned: String = basename
        .chars()
        .map(|character| {
            if character.is_control()
                || matches!(character, ':' | '*' | '?' | '"' | '<' | '>' | '|')
            {
                '_'
            } else {
                character
            }
        })
        .collect();
    let cleaned = cleaned.trim_matches(|c: char| c == '.' || c.is_whitespace());
    let (stem, extension) = match cleaned.rsplit_once('.') {
        None => (cleaned, ""),
        Some((stem, ext))
            if supported_extensions()
                .binary_search(&ext.to_ascii_lowercase())
                .is_ok() =>
        {
            (stem, &cleaned[stem.len()..])
        }
        Some((stem, _)) => (stem, ".bin"),
    };
    let stem = stem.trim_matches(|c: char| c == '.' || c.is_whitespace());
    let mut name = if stem.is_empty() {
        safe_component(document_id)
    } else {
        let device = stem
            .split('.')
            .next()
            .expect("split always has a segment")
            .trim_end()
            .to_ascii_uppercase();
        let reserved = matches!(
            device.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        ) || device
            .strip_prefix("COM")
            .or_else(|| device.strip_prefix("LPT"))
            .is_some_and(|suffix| {
                matches!(
                    suffix,
                    "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                )
            });
        let mut name = if reserved {
            String::from("_")
        } else {
            String::new()
        };
        let budget = 120 - name.len() - extension.len();
        name.push_str(&stem[..stem.floor_char_boundary(budget)]);
        name
    };
    name.push_str(extension);
    name
}

/// A document id as a path component.
fn safe_component(document_id: &str) -> String {
    document_id
        .chars()
        .filter(|character| character.is_ascii_alphanumeric())
        .take(64)
        .collect()
}

/// Remove staged originals older than [`STAGED_ORIGINAL_TTL`].
///
/// Best effort: a copy another process still needs is only removed once its
/// directory is old, and a failure to prune never blocks opening a document.
fn prune_staged(root: &Path) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    let now = std::time::SystemTime::now();
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if !metadata.is_dir() {
            continue;
        }
        let expired = metadata
            .modified()
            .ok()
            .and_then(|modified| now.duration_since(modified).ok())
            .is_some_and(|age| age > STAGED_ORIGINAL_TTL);
        if expired {
            if let Err(error) = std::fs::remove_dir_all(&path) {
                tracing::debug!(
                    path = %path.display(),
                    error = %error,
                    "Failed to prune a staged original"
                );
            }
        }
    }
}

// =============================================================================
// Import
// =============================================================================

/// A file that could not be imported.
#[derive(Debug, Clone, Serialize)]
pub struct FailedImport {
    /// The path that failed.
    pub path: String,
    /// Why it failed.
    pub message: String,
}

impl From<FailedFile> for FailedImport {
    fn from(failure: FailedFile) -> Self {
        Self {
            path: failure.path.to_string_lossy().into_owned(),
            message: failure.message,
        }
    }
}

/// Failures attributable to one import request.
#[derive(Debug, Clone, Serialize)]
pub struct ImportReport {
    /// Files this request could not import.
    pub failed: Vec<FailedImport>,
}

/// Import files into a collection and return any publication failures.
///
/// Indexing runs separately. Re-read the listing for successful imports.
#[tauri::command]
pub async fn start_import(
    paths: Vec<String>,
    collection_id: CollectionId,
    state: State<'_, AppState>,
) -> CommandResult<ImportReport> {
    let namespace_id = collection_id.namespace();
    tracing::info!(
        "Importing {} file(s) into collection {}",
        paths.len(),
        namespace_id
    );

    let paths: Vec<PathBuf> = paths.into_iter().map(PathBuf::from).collect();
    let report = state.pipeline.import_files(namespace_id, paths).await;
    for failure in &report.failed {
        tracing::error!(
            path = %failure.path.display(),
            error = %failure.message,
            "Import failed"
        );
    }

    Ok(ImportReport {
        failed: report.failed.into_iter().map(FailedImport::from).collect(),
    })
}

/// Read retained failure details for the collection's current or latest import period.
#[tauri::command]
pub async fn get_import_failures(
    collection_id: CollectionId,
    state: State<'_, AppState>,
) -> CommandResult<Vec<FailedImport>> {
    Ok(state
        .pipeline
        .get_import_failures(&collection_id.namespace().to_string())
        .await
        .into_iter()
        .map(FailedImport::from)
        .collect())
}

/// The import formats supported by this build.
#[derive(Debug, Clone, Serialize)]
pub struct ImportCapabilities {
    /// File extensions, without the dot, that this build's extractor handles.
    pub extensions: Vec<String>,
}

/// Return the file extensions claimed by the linked Xberg extractors.
#[tauri::command]
pub fn get_import_capabilities() -> ImportCapabilities {
    ImportCapabilities {
        extensions: supported_extensions(),
    }
}

// =============================================================================
// Pipeline actions
// =============================================================================

/// Progress for every collection with active work or a retained import result.
#[tauri::command]
pub async fn get_pipeline_progress(
    state: State<'_, AppState>,
) -> CommandResult<Vec<PipelineProgress>> {
    Ok(state.pipeline.get_all_progress().await)
}

/// Create another extraction of a document's stored original.
///
/// The supplied preferences apply only to this run. The new immutable result
/// does not change the current selection.
#[tauri::command]
pub async fn create_extraction(
    collection_id: CollectionId,
    document_id: String,
    preferences: OcrPreferences,
    state: State<'_, AppState>,
) -> CommandResult<()> {
    let namespace_id = collection_id.namespace();
    tracing::info!("Creating extraction of {document_id} in {namespace_id}");
    state
        .pipeline
        .create_extraction(namespace_id, &document_id, preferences)
        .await
        .map_err(extraction_command_error)
}

/// Preview the number of distinct selected IDs currently eligible for an action.
#[tauri::command]
pub async fn preview_document_batch(
    collection_id: CollectionId,
    document_ids: Vec<String>,
    action: BatchAction,
    state: State<'_, AppState>,
) -> CommandResult<BatchPreview> {
    let namespace = require_collection(&state, collection_id).await?;
    state
        .pipeline
        .preview_document_batch(namespace, document_ids, action)
        .await
        .storage_err()
}

/// Trash distinct selected members that are still active in the collection.
#[tauri::command]
pub async fn trash_documents(
    collection_id: CollectionId,
    document_ids: Vec<String>,
    state: State<'_, AppState>,
) -> CommandResult<BatchReport> {
    let namespace = require_collection(&state, collection_id).await?;
    Ok(state
        .pipeline
        .trash_documents(namespace, document_ids)
        .await?)
}

/// Extract distinct active members' local originals using one preferences snapshot.
#[tauri::command]
pub async fn reextract_documents(
    collection_id: CollectionId,
    document_ids: Vec<String>,
    preferences: OcrPreferences,
    state: State<'_, AppState>,
) -> CommandResult<BatchReport> {
    let namespace = require_collection(&state, collection_id).await?;
    state
        .pipeline
        .reextract_documents(namespace, document_ids, preferences)
        .await
        .map_err(extraction_command_error)
}

fn extraction_command_error(error: anyhow::Error) -> CommandError {
    match error.downcast::<OcrPreferencesError>() {
        Ok(invalid) => CommandError::external(invalid.to_string()),
        Err(error) => error.into(),
    }
}

/// Make a retained extraction current and queue search reconciliation.
#[tauri::command]
pub async fn select_extraction(
    collection_id: CollectionId,
    document_id: String,
    revision: String,
    state: State<'_, AppState>,
) -> CommandResult<()> {
    Ok(state
        .pipeline
        .select_extraction(collection_id.namespace(), &document_id, &revision)
        .await?)
}

/// Trash a document: hide it and its figures from listings, search and
/// research tools. Reversible, not secure erasure.
#[tauri::command]
pub async fn trash_document(
    collection_id: CollectionId,
    document_id: String,
    state: State<'_, AppState>,
) -> CommandResult<()> {
    let namespace_id = collection_id.namespace();
    tracing::info!("Trashing document {document_id} in {namespace_id}");
    state
        .pipeline
        .trash_document(namespace_id, &document_id)
        .await?;
    Ok(())
}

/// Restore a trashed document: its evidence is exposed again without
/// extracting anything.
#[tauri::command]
pub async fn restore_document(
    collection_id: CollectionId,
    document_id: String,
    state: State<'_, AppState>,
) -> CommandResult<()> {
    let namespace_id = collection_id.namespace();
    tracing::info!("Restoring document {document_id} in {namespace_id}");
    state
        .pipeline
        .restore_document(namespace_id, &document_id)
        .await?;
    Ok(())
}
