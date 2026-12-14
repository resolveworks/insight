//! Bounded local imports. A request drives its own paths, using shared admission
//! for Iroh adds and extraction/publication.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as SyncMutex, Weak};

use anyhow::Context;
use futures::{stream, StreamExt};
use iroh_docs::NamespaceId;
use tokio::sync::{Mutex, RwLockReadGuard, Semaphore, SemaphorePermit};
use tokio_util::sync::CancellationToken;

use crate::extraction::extract_cancellable;
use crate::ocr::OcrPreferences;
use crate::storage::Storage;

use super::admission::LocalOperation;
use super::progress::ImportRequest;
use super::Pipeline;

// Xberg parallelizes inside a document, and milli also needs CPU. Limit both
// the number of parsers and the original bytes they can load. A larger original
// takes the entire byte budget, rather than being rejected.
const STORE_LANES: usize = 2;
const EXTRACTION_LANES: usize = 2;
const EXTRACTION_BYTES: u32 = 128 * 1024 * 1024;
// One request can feed every stage, but cannot line up its whole path list
// ahead of another request on the fair Tokio semaphores.
pub(super) const LOOK_AHEAD: usize = EXTRACTION_LANES + STORE_LANES;

/// One imported file or existing collection member.
#[derive(Debug, Clone)]
pub struct ImportedFile {
    /// Imported path.
    pub path: PathBuf,
    /// Original content hash.
    pub document_id: String,
    /// Whether the source was already a collection member.
    pub duplicate: bool,
}

/// One file that could not be imported.
#[derive(Debug, Clone)]
pub struct FailedFile {
    /// Failed path.
    pub path: PathBuf,
    /// Failure explanation.
    pub message: String,
}

/// Per-file completed import outcomes.
#[derive(Debug, Clone, Default)]
pub struct ImportReport {
    /// Publications and existing members.
    pub imported: Vec<ImportedFile>,
    /// Failures attributable to this request only.
    pub failed: Vec<FailedFile>,
}

type Key = (NamespaceId, String);
type Candidates = SyncMutex<HashMap<Key, Weak<Mutex<()>>>>;

pub(super) struct ImportAdmission {
    store: Semaphore,
    extract: Semaphore,
    bytes: Semaphore,
    candidates: Candidates,
}

impl Default for ImportAdmission {
    fn default() -> Self {
        Self {
            store: Semaphore::new(STORE_LANES),
            extract: Semaphore::new(EXTRACTION_LANES),
            bytes: Semaphore::new(EXTRACTION_BYTES as usize),
            candidates: Candidates::default(),
        }
    }
}

impl ImportAdmission {
    fn candidate(&self, namespace_id: NamespaceId, document_id: &str) -> Candidate<'_> {
        let key = (namespace_id, document_id.to_owned());
        let mut active = self
            .candidates
            .lock()
            .expect("import candidate map poisoned");
        let slot = active.entry(key.clone()).or_default();
        let lane = slot.upgrade().unwrap_or_else(|| {
            let lane = Arc::new(Mutex::new(()));
            *slot = Arc::downgrade(&lane);
            lane
        });
        Candidate {
            key,
            lane: Some(lane),
            candidates: &self.candidates,
        }
    }

    async fn extraction(
        &self,
        size: u64,
        cancel: &CancellationToken,
    ) -> anyhow::Result<(SemaphorePermit<'_>, SemaphorePermit<'_>)> {
        let lanes = acquire(&self.extract, 1, cancel).await?;
        let size = size.clamp(1, u64::from(EXTRACTION_BYTES)) as u32;
        let bytes = acquire(&self.bytes, size, cancel).await?;
        Ok((lanes, bytes))
    }
}

struct Candidate<'a> {
    key: Key,
    lane: Option<Arc<Mutex<()>>>,
    candidates: &'a Candidates,
}

impl Drop for Candidate<'_> {
    fn drop(&mut self) {
        let mut active = self
            .candidates
            .lock()
            .expect("import candidate map poisoned");
        drop(self.lane.take());
        if active[&self.key].strong_count() == 0 {
            active.remove(&self.key);
        }
    }
}

async fn acquire<'a>(
    semaphore: &'a Semaphore,
    permits: u32,
    cancel: &CancellationToken,
) -> anyhow::Result<SemaphorePermit<'a>> {
    tokio::select! {
        biased;
        _ = cancel.cancelled() => anyhow::bail!("local operation cancelled"),
        permit = semaphore.acquire_many(permits) => Ok(permit.expect("admission semaphores stay open")),
    }
}

impl Pipeline {
    /// Import paths into storage and queue new publications for background indexing.
    /// The request keeps running if its caller stops awaiting the report.
    pub async fn import_files(
        self: &Arc<Self>,
        namespace_id: NamespaceId,
        paths: Vec<PathBuf>,
    ) -> ImportReport {
        if paths.is_empty() {
            return ImportReport::default();
        }
        let (operation, ocr) = match self
            .operations
            .enter(namespace_id)
            .and_then(|operation| Ok((operation, self.ocr_preferences()?)))
        {
            Ok(snapshot) => snapshot,
            Err(error) => {
                return ImportReport {
                    imported: Vec::new(),
                    failed: paths
                        .into_iter()
                        .map(|path| FailedFile {
                            path,
                            message: format!("{error:#}"),
                        })
                        .collect(),
                }
            }
        };
        let request = self
            .progress
            .begin_import(&namespace_id.to_string(), paths.len())
            .await;
        let pipeline = self.clone();
        // One owner per invocation, not one task per path. Holding admission
        // here also shields a started publication from a dropped caller.
        tokio::spawn(async move {
            pipeline
                .run_import(namespace_id, paths, request, operation, ocr)
                .await
        })
        .await
        .expect("import request task panicked")
    }

    async fn run_import(
        &self,
        namespace_id: NamespaceId,
        paths: Vec<PathBuf>,
        request: ImportRequest,
        operation: LocalOperation,
        ocr: OcrPreferences,
    ) -> ImportReport {
        let mut report = ImportReport::default();
        let files = stream::iter(paths)
            .map(|path| async {
                let result = self
                    .import_file(namespace_id, &path, &request, &ocr, operation.cancel())
                    .await;
                (path, result)
            })
            .buffer_unordered(LOOK_AHEAD);
        tokio::pin!(files);
        while let Some((path, result)) = files.next().await {
            let failure = match result {
                Ok((document_id, duplicate)) => {
                    report.imported.push(ImportedFile {
                        path,
                        document_id,
                        duplicate,
                    });
                    None
                }
                Err(error) => Some(FailedFile {
                    path,
                    message: error.to_string(),
                }),
            };
            if let Some(failure) = &failure {
                report.failed.push(failure.clone());
            }
            request.settle(failure).await;
        }
        self.index_queue.content_changed().await;
        report
    }

    async fn import_file(
        &self,
        namespace_id: NamespaceId,
        path: &Path,
        request: &ImportRequest,
        ocr: &OcrPreferences,
        cancel: &CancellationToken,
    ) -> anyhow::Result<(String, bool)> {
        let prepared = {
            let _slot = acquire(&self.imports.store, 1, cancel).await?;
            self.import_storage(cancel)
                .await?
                .prepare_import(namespace_id, path)
                .await?
        };
        let document_id = prepared.document_id.clone();
        if prepared.duplicate {
            return Ok((document_id, true));
        }

        let candidate = self.imports.candidate(namespace_id, &document_id);
        let key = tokio::select! {
            biased;
            _ = cancel.cancelled() => anyhow::bail!("local operation cancelled"),
            key = candidate.lane.as_ref().expect("live import candidate").lock() => key,
        };
        if self
            .import_storage(cancel)
            .await?
            .has_document_member(namespace_id, &document_id)
            .await?
        {
            return Ok((document_id, true));
        }
        // Extraction and bulk publication share the same lane; no parsed
        // artifacts wait in a queue.
        let duplicate = {
            let _extraction = self.imports.extraction(prepared.size, cancel).await?;
            let extraction = {
                let reading = request.reading(prepared.name.clone()).await;
                let bytes = self.original_bytes(&document_id, cancel).await?;
                extract_cancellable(
                    bytes,
                    &prepared.name,
                    ocr,
                    cancel,
                    Some(reading.page_counter()),
                )
                .await?
            };
            anyhow::ensure!(!cancel.is_cancelled(), "local operation cancelled");
            // Once publication starts, drain it through catalog, selection and
            // membership writes even if the operation is subsequently cancelled.
            self.import_storage(cancel)
                .await?
                .publish_import(namespace_id, prepared, extraction)
                .await?
                .duplicate
        };
        drop(key);
        drop(candidate);
        if duplicate {
            return Ok((document_id, true));
        }
        self.index_queue
            .enqueue(namespace_id, document_id.clone())
            .await;
        Ok((document_id, false))
    }

    // Waiting for access may be cancelled; a started Iroh operation is
    // awaited so the store cannot be closed underneath it.
    async fn import_storage(
        &self,
        cancel: &CancellationToken,
    ) -> anyhow::Result<RwLockReadGuard<'_, Storage>> {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => anyhow::bail!("local operation cancelled"),
            storage = self.storage.read() => Ok(storage),
        }
    }

    async fn original_bytes(
        &self,
        document_id: &str,
        cancel: &CancellationToken,
    ) -> anyhow::Result<Vec<u8>> {
        self.import_storage(cancel)
            .await?
            .blob(document_id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("original {document_id} is unavailable"))
    }

    fn ocr_preferences(&self) -> anyhow::Result<OcrPreferences> {
        let ocr = self
            .settings
            .load()
            .context("reading extraction preferences")?
            .ocr;
        ocr.validate()?;
        Ok(ocr)
    }

    /// Run with the requested preferences without changing the shared selection.
    pub async fn create_extraction(
        self: &Arc<Self>,
        namespace_id: NamespaceId,
        document_id: &str,
        preferences: OcrPreferences,
    ) -> anyhow::Result<()> {
        preferences.validate()?;
        let operation = self.operations.enter(namespace_id)?;
        let pipeline = self.clone();
        let document_id = document_id.to_owned();
        tokio::spawn(async move {
            let collection = namespace_id.to_string();
            pipeline.progress.add_background(&collection).await;
            let result = pipeline
                .create_extraction_inner(
                    namespace_id,
                    &document_id,
                    &preferences,
                    operation.cancel(),
                )
                .await;
            pipeline.index_queue.content_changed().await;
            pipeline.progress.finish_background(&collection).await;
            anyhow::ensure!(
                result?,
                "document {document_id} is not an active member with an available original"
            );
            Ok(())
        })
        .await?
    }

    /// Run one extraction, returning false if currently ineligible.
    pub(super) async fn create_extraction_inner(
        &self,
        namespace_id: NamespaceId,
        document_id: &str,
        ocr: &OcrPreferences,
        cancel: &CancellationToken,
    ) -> anyhow::Result<bool> {
        let size = {
            let storage = self.import_storage(cancel).await?;
            if storage
                .active_document(namespace_id, document_id)
                .await?
                .is_none()
            {
                return Ok(false);
            }
            storage.original_size(document_id).await?
        };
        let Some(size) = size else { return Ok(false) };
        let _extraction = self.imports.extraction(size, cancel).await?;
        let (name, bytes) = {
            // Admission may wait behind other work. Check again at the point
            // of use, without requiring the selected extraction to be local.
            let storage = self.import_storage(cancel).await?;
            let Some(record) = storage.active_document(namespace_id, document_id).await? else {
                return Ok(false);
            };
            let Some(bytes) = storage.blob(document_id).await? else {
                return Ok(false);
            };
            (record.name, bytes)
        };
        let extraction = extract_cancellable(bytes, &name, ocr, cancel, None).await?;
        anyhow::ensure!(!cancel.is_cancelled(), "local operation cancelled");
        self.import_storage(cancel)
            .await?
            .publish_extraction(namespace_id, document_id, extraction)
            .await?;
        Ok(true)
    }
}
