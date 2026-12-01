//! Document listing, reading, citation, figure, original and import commands.
//!
//! Every read is the scoped [`crate::core::Research`] operation the chat tools use: the
//! collection, the document's current membership and the evidence revision are
//! checked in Rust, text is sliced in Rust, and the boundary returns app-owned
//! summaries, passages, citations and transports. Offsets are UTF-8 byte
//! offsets into one revision's text; no client uses them as character or
//! UTF-16 indices.
//!
//! Byte-sized inputs are bounded here: a listing page, a search result set, a
//! find result set, the context around a citation and a single passage all have
//! a maximum, so a malformed caller cannot ask the backend to materialise a
//! collection in one response.

use std::path::{Path, PathBuf};
use std::time::Duration;

use iroh_docs::store::Query;
use iroh_docs::NamespaceId;
use serde::Serialize;
use tauri::ipc::Response;
use tauri::{Manager, State};
use tauri_plugin_opener::OpenerExt;

use super::CollectionId;
use crate::capabilities;
use crate::core::extraction::MAX_ORIGINAL_BYTES;
use crate::core::research::MAX_PASSAGE_BYTES;
use crate::core::storage::blob_key;
use crate::core::{
    AppState, Citation, DocumentOutline, DocumentPage, DocumentSummary, Passage, PipelineProgress,
    SearchResponse,
};
use crate::error::{CommandError, CommandResult, ResultExt};

/// Largest page a single `get_documents` call returns.
pub const MAX_DOCUMENT_PAGE: usize = 200;

/// Largest number of ranked hits a single search returns.
pub const MAX_SEARCH_HITS: usize = 50;

/// Largest number of matches a single find-in-document returns.
pub const MAX_FIND_MATCHES: usize = 100;

/// Largest context a citation or a find match shows on each side.
pub const MAX_CONTEXT_BYTES: usize = 2 * 1024;

/// Largest figure a single `get_document_figure` response carries.
pub const MAX_FIGURE_BYTES: usize = 64 * 1024 * 1024;

/// How long a staged copy of an original is kept for the OS viewer.
const STAGED_ORIGINAL_TTL: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// Event payload for a collection whose document listing may have changed.
///
/// Carries only the identity: listeners re-read storage through the document
/// reads.
#[derive(Debug, Clone, Serialize)]
pub struct CollectionInvalidated {
    pub collection_id: String,
}

// =============================================================================
// Listing and summaries
// =============================================================================

/// One page of a collection's documents.
///
/// Reads only membership and result records: listing never materialises
/// evidence text or image bytes.
#[tauri::command]
pub async fn get_documents(
    collection_id: CollectionId,
    include_trashed: bool,
    offset: usize,
    limit: usize,
    state: State<'_, AppState>,
) -> CommandResult<DocumentPage> {
    let page = state
        .research()
        .documents(
            collection_id.namespace(),
            include_trashed,
            offset,
            limit.min(MAX_DOCUMENT_PAGE),
        )
        .await?;
    Ok(page)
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

/// A document's reader projection: revision, units, locations, figures and
/// diagnostics, without its text.
#[tauri::command]
pub async fn get_document_outline(
    collection_id: CollectionId,
    document_id: String,
    state: State<'_, AppState>,
) -> CommandResult<DocumentOutline> {
    let outline = state
        .research()
        .outline(collection_id.namespace(), &document_id)
        .await?;
    Ok(outline)
}

// =============================================================================
// Reading
// =============================================================================

/// Read a bounded window of a document's current evidence.
///
/// `revision` is checked when the caller has one: a citation from other
/// evidence is `stale_revision`, never silently applied to this text. A
/// document with no readable extraction is `not_extracted`; a member whose
/// evidence has not downloaded is `waiting_for_content`.
#[tauri::command]
pub async fn read_document(
    collection_id: CollectionId,
    document_id: String,
    revision: Option<String>,
    start_byte: usize,
    max_bytes: usize,
    state: State<'_, AppState>,
) -> CommandResult<Passage> {
    let passage = state
        .research()
        .read(
            collection_id.namespace(),
            &document_id,
            revision.as_deref(),
            start_byte,
            max_bytes.clamp(1, MAX_PASSAGE_BYTES),
        )
        .await?;
    Ok(passage)
}

/// Open a citation: the cited bytes with bounded context around them.
///
/// The citation's collection, document, revision and range are checked when the
/// passage is served, so a citation from a stale run, another collection or a
/// trashed document is explicitly unavailable.
#[tauri::command]
pub async fn resolve_citation(
    collection_id: CollectionId,
    citation: Citation,
    context_bytes: usize,
    state: State<'_, AppState>,
) -> CommandResult<Passage> {
    let passage = state
        .research()
        .citation(
            collection_id.namespace(),
            &citation,
            context_bytes.min(MAX_CONTEXT_BYTES),
        )
        .await?;
    Ok(passage)
}

/// Every literal occurrence of `query` in a document's complete evidence.
///
/// The find runs over the whole stored text, not the search index, so text
/// beyond the index's coverage is found too.
#[tauri::command]
pub async fn find_in_document(
    collection_id: CollectionId,
    document_id: String,
    query: String,
    limit: usize,
    context_bytes: usize,
    state: State<'_, AppState>,
) -> CommandResult<Vec<Passage>> {
    let passages = state
        .research()
        .find(
            collection_id.namespace(),
            &document_id,
            &query,
            limit.min(MAX_FIND_MATCHES),
            context_bytes.min(MAX_CONTEXT_BYTES),
        )
        .await?;
    Ok(passages)
}

/// Ranked search over one collection's active, ready documents.
#[tauri::command]
pub async fn search_documents(
    collection_id: CollectionId,
    query: String,
    limit: usize,
    state: State<'_, AppState>,
) -> CommandResult<SearchResponse> {
    let response = state
        .research()
        .search(
            collection_id.namespace(),
            &query,
            limit.min(MAX_SEARCH_HITS),
        )
        .await?;
    Ok(response)
}

// =============================================================================
// Figures
// =============================================================================

/// A figure's bytes, checked against the document's current revision.
///
/// The response is raw bytes: the media type comes from the figure handle in
/// the document's outline, so the frontend builds the `Blob` without a base64
/// round trip through JSON.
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
        .figure(
            collection_id.namespace(),
            &document_id,
            &revision,
            occurrence,
        )
        .await?;
    if figure.bytes.len() > MAX_FIGURE_BYTES {
        return Err(CommandError::figure_too_large(
            figure.bytes.len(),
            MAX_FIGURE_BYTES,
        ));
    }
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
/// An accepted original is openable whether its extraction is pending, ready or
/// failed: membership and the stored bytes are the only requirements. The bytes
/// are streamed from the blob store into a staging copy named after the
/// imported basename, so a large original is never buffered and a name without
/// an extension is opened as it is.
#[tauri::command]
pub async fn open_document_original<R: tauri::Runtime>(
    collection_id: CollectionId,
    document_id: String,
    app: tauri::AppHandle<R>,
    state: State<'_, AppState>,
) -> CommandResult<()> {
    let namespace_id = collection_id.namespace();

    let (blobs, name, hash) = {
        let storage = state.storage.read().await;
        let head = storage
            .document_head(namespace_id, &document_id)
            .await
            .storage_err()?
            .ok_or_else(|| CommandError::document_not_found(&document_id))?;
        let record = head.record.as_ref().ok_or_else(|| {
            CommandError::waiting_for_content(
                &document_id,
                format!("document {document_id}'s membership has not downloaded yet"),
            )
        })?;
        if !record.is_active() {
            return Err(CommandError::document_not_found(&document_id));
        }
        if !storage.blob_available(&document_id).await.storage_err()? {
            return Err(CommandError::waiting_for_content(
                &document_id,
                format!("document {document_id}'s original has not downloaded yet"),
            ));
        }

        // The original is the blob its `blob/<hash>` entry points at. Reading
        // the entry's content hash (rather than parsing the id) keeps the hash
        // type out of this crate and lets the store stream the bytes below.
        let entry = {
            let doc = storage
                .docs()
                .open(namespace_id)
                .await
                .storage_err()?
                .ok_or_else(CommandError::collection_not_found)?;
            let entry = doc
                .get_one(
                    Query::single_latest_per_key().key_exact(blob_key(&document_id).into_bytes()),
                )
                .await
                .storage_err()?;
            doc.close().await.storage_err()?;
            entry
        };
        let entry = entry.ok_or_else(|| {
            CommandError::waiting_for_content(
                &document_id,
                format!("document {document_id} has no published original entry"),
            )
        })?;
        (
            storage.blobs.clone(),
            record.name.clone(),
            entry.content_hash(),
        )
    };

    let path = stage_original(&app, &document_id, &name).await?;
    if let Err(error) = blobs.export(hash, &path).await {
        // A partially written copy is useless; drop it rather than leave the
        // OS opener a truncated file to find later.
        if let Some(directory) = path.parent() {
            let _ = std::fs::remove_dir_all(directory);
        }
        return Err(CommandError::storage(format!(
            "failed to stage the original: {error}"
        )));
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
    tokio::fs::create_dir_all(&directory).await?;
    Ok(directory.join(staged_file_name(name, document_id)))
}

/// The file name a staged original is opened under.
///
/// Only the basename is used, separators and control characters are replaced,
/// and the result is truncated: a shared document's name never chooses a path.
/// A name without an extension, or one that sanitizes to nothing, still yields
/// a file rather than an error.
fn staged_file_name(name: &str, document_id: &str) -> String {
    let basename = Path::new(name)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let cleaned: String = basename
        .chars()
        .map(|character| {
            if character.is_control()
                || matches!(
                    character,
                    '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'
                )
            {
                '_'
            } else {
                character
            }
        })
        .take(120)
        .collect();
    let cleaned = cleaned.trim().trim_matches('.').to_string();
    if cleaned.is_empty() {
        safe_component(document_id)
    } else {
        cleaned
    }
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

/// A file this import accepted, with the member it produced.
///
/// Acceptance means membership is durable; the summary says what is known about
/// the document's extraction at that moment, so a caller can show a pending or
/// already-present member without re-reading the listing.
#[derive(Debug, Clone, Serialize)]
pub struct AcceptedImport {
    /// The imported path.
    pub path: String,
    /// The document's original hash, which is its id.
    pub document_id: String,
    /// Whether these bytes were already a member; nothing was renamed or
    /// restored.
    pub duplicate: bool,
    /// The member's name, as the collection records it.
    pub name: Option<String>,
    /// The member as a listing reports it.
    pub summary: DocumentSummary,
}

/// A file this import could not accept.
#[derive(Debug, Clone, Serialize)]
pub struct FailedImport {
    /// The path that failed.
    pub path: String,
    /// Why it failed.
    pub message: String,
}

/// The outcome of an import, file by file.
///
/// One bad file never discards the rest of the batch.
#[derive(Debug, Clone, Serialize)]
pub struct ImportReport {
    /// Files this import accepted.
    pub accepted: Vec<AcceptedImport>,
    /// Files this import could not accept.
    pub failed: Vec<FailedImport>,
}

/// Import files into a collection.
///
/// Each original is streamed into blobs and published with its membership, and
/// extraction follows independently: a failed or slow extraction never loses
/// an accepted file. An unsupported or corrupt file is accepted here and then
/// reported as a failed extraction, which is a verdict about the input and not
/// about the import.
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

    let research = state.research();
    let mut accepted = Vec::with_capacity(report.imported.len());
    for imported in report.imported {
        let summary = research
            .document(namespace_id, &imported.document_id)
            .await?
            .ok_or_else(|| {
                CommandError::internal(format!(
                    "imported document {} is not recorded in collection {namespace_id}",
                    imported.document_id
                ))
            })?;
        accepted.push(AcceptedImport {
            path: imported.path.display().to_string(),
            document_id: imported.document_id,
            duplicate: imported.duplicate,
            name: summary.name.clone(),
            summary,
        });
    }

    Ok(ImportReport {
        accepted,
        failed: report
            .failed
            .into_iter()
            .map(|failure| FailedImport {
                path: failure.path.display().to_string(),
                message: failure.message,
            })
            .collect(),
    })
}

/// What this build can actually import.
#[derive(Debug, Clone, Serialize)]
pub struct ImportCapabilities {
    /// File extensions, without the dot, that this build's extractor handles.
    pub extensions: Vec<String>,
    /// Largest original, in bytes, this build accepts and hands to the
    /// extractor.
    pub max_original_bytes: u64,
}

/// The extractor's actual import surface, not a website's format list.
#[tauri::command]
pub fn get_import_capabilities() -> ImportCapabilities {
    ImportCapabilities {
        extensions: capabilities::SUPPORTED_EXTENSIONS
            .iter()
            .map(|extension| extension.to_string())
            .collect(),
        max_original_bytes: MAX_ORIGINAL_BYTES,
    }
}

// =============================================================================
// Pipeline actions
// =============================================================================

/// Progress for every collection with work in flight.
///
/// Store, extract and index are the three live stages; each reports pending,
/// active, completed and failed counts.
#[tauri::command]
pub async fn get_pipeline_progress(
    state: State<'_, AppState>,
) -> CommandResult<Vec<PipelineProgress>> {
    Ok(state.pipeline.get_all_progress().await)
}

/// Re-extract a document whose extraction failed.
///
/// The retry is explicit: nothing re-runs a recorded failure on its own.
#[tauri::command]
pub async fn retry_extraction(
    collection_id: CollectionId,
    document_id: String,
    state: State<'_, AppState>,
) -> CommandResult<()> {
    let namespace_id = collection_id.namespace();
    tracing::info!("Retrying extraction of {document_id} in {namespace_id}");
    if let Err(error) = state
        .pipeline
        .retry_extraction(namespace_id, &document_id)
        .await
    {
        return Err(action_error(&state, namespace_id, &document_id, error).await);
    }
    Ok(())
}

/// Extract a pending original whose importer is unavailable.
#[tauri::command]
pub async fn process_pending(
    collection_id: CollectionId,
    document_id: String,
    state: State<'_, AppState>,
) -> CommandResult<()> {
    let namespace_id = collection_id.namespace();
    tracing::info!("Processing pending document {document_id} in {namespace_id}");
    if let Err(error) = state
        .pipeline
        .process_pending(namespace_id, &document_id)
        .await
    {
        return Err(action_error(&state, namespace_id, &document_id, error).await);
    }
    Ok(())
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
    if let Err(error) = state
        .pipeline
        .trash_document(namespace_id, &document_id)
        .await
    {
        return Err(action_error(&state, namespace_id, &document_id, error).await);
    }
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
    if let Err(error) = state
        .pipeline
        .restore_document(namespace_id, &document_id)
        .await
    {
        return Err(action_error(&state, namespace_id, &document_id, error).await);
    }
    Ok(())
}

/// Classify a refused pipeline action by the document's current state.
///
/// The pipeline is the authority on what work it will accept; this only turns a
/// refusal into the same structured states the reads use, so the caller can say
/// "not in this collection" or "content has not downloaded" instead of showing
/// an operation message.
async fn action_error(
    state: &AppState,
    namespace_id: NamespaceId,
    document_id: &str,
    error: anyhow::Error,
) -> CommandError {
    let head = {
        let storage = state.storage.read().await;
        storage.document_head(namespace_id, document_id).await
    };
    match head {
        Ok(None) => CommandError::document_not_found(document_id),
        Ok(Some(head)) if head.record.is_none() => CommandError::waiting_for_content(
            document_id,
            format!("document {document_id}'s membership has not downloaded yet"),
        ),
        Ok(Some(head)) if !head.is_active() => CommandError::document_not_found(document_id),
        Ok(Some(_)) => CommandError::storage(format!("{error:#}")),
        Err(read_error) => CommandError::storage(format!(
            "{error:#}; reading its state failed: {read_error:#}"
        )),
    }
}
