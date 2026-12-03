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

use super::CollectionId;
use crate::core::extraction::{supported_extensions, MAX_ORIGINAL_BYTES};
use crate::core::{
    AppState, DocumentExtraction, DocumentPage, DocumentSummary, ExtractionRange, PipelineProgress,
};
use crate::error::{CommandError, CommandResult};

/// Largest page a single `get_documents` call returns.
pub const MAX_DOCUMENT_PAGE: usize = 200;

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

// =============================================================================
// Figures
// =============================================================================

/// A figure's bytes, read from the extraction root the caller names.
///
/// The response is raw bytes: the media type comes from the figure handle in
/// the extraction, so the frontend builds the `Blob` without a base64 round
/// trip through JSON. The payload bound is applied to the figure's stored size
/// before any bytes are read; this command never materializes an over-sized
/// image.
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

/// A file this import accepted, with the member it produced.
///
/// Acceptance means the file was extracted and its membership published; the
/// summary says what is known about the document at that moment, so a caller
/// can show a waiting or already-present member without re-reading the listing.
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
/// Each original is streamed into blobs, extracted and only then published
/// with its membership, so an accepted file is readable. An unsupported or
/// corrupt file is reported as a failed import and leaves no member behind.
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
///
/// Both halves are the linked build's: the extensions are the ones Xberg's
/// registered extractors claim, and the size bound is the one storage and the
/// extractor enforce.
#[tauri::command]
pub fn get_import_capabilities() -> ImportCapabilities {
    ImportCapabilities {
        extensions: supported_extensions(),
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

/// Create another extraction of a document's stored original.
///
/// The extraction is explicit and records a new immutable result; it never
/// mutates or selects an earlier one. Nothing extracts again on its own.
#[tauri::command]
pub async fn create_extraction(
    collection_id: CollectionId,
    document_id: String,
    state: State<'_, AppState>,
) -> CommandResult<()> {
    let namespace_id = collection_id.namespace();
    tracing::info!("Creating extraction of {document_id} in {namespace_id}");
    state
        .pipeline
        .create_extraction(namespace_id, &document_id)
        .await?;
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
