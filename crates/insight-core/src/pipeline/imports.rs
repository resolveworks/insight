//! Bounded local imports. A request drives its own paths, using shared admission
//! for Iroh adds, extraction/publication and outstanding index acknowledgements.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as SyncMutex, Weak};

use anyhow::Context;
use futures::{stream, StreamExt};
use iroh_docs::NamespaceId;
use serde::Serialize;
use tokio::sync::{Mutex, RwLockReadGuard, Semaphore, SemaphorePermit};
use tokio_util::sync::CancellationToken;

use crate::extraction::extract_cancellable;
use crate::ocr::OcrPreferences;
use crate::storage::Storage;

use super::admission::LocalOperation;
use super::index_queue::ImportIndexOutcome;
use super::progress::ImportRequest;
use super::Pipeline;

// Xberg parallelizes inside a document, and milli also needs CPU. Limit both
// the number of parsers and the original bytes they can load. A larger original
// takes the entire byte budget, rather than being rejected.
const STORE_LANES: usize = 2;
const EXTRACTION_LANES: usize = 2;
const EXTRACTION_BYTES: u32 = 128 * 1024 * 1024;
const INDEX_OUTSTANDING: usize = 8;
// One request can feed every stage, but cannot line up its whole path list
// ahead of another request on the fair Tokio semaphores.
const LOOK_AHEAD: usize = INDEX_OUTSTANDING + STORE_LANES;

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

/// Whether a file failed before or after being published.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportFailureKind {
    /// The file could not be imported.
    Import,
    /// The file was imported but could not be indexed for search.
    Index,
}

/// One failed import or search preparation.
#[derive(Debug, Clone)]
pub struct FailedFile {
    /// Failed path.
    pub path: PathBuf,
    /// Failure explanation.
    pub message: String,
    /// Whether the document was published.
    pub kind: ImportFailureKind,
}

/// Per-file completed import outcomes.
#[derive(Debug, Clone, Default)]
pub struct ImportReport {
    /// Publications and existing members, including index failures.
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
    index: Semaphore,
    candidates: Candidates,
}

impl Default for ImportAdmission {
    fn default() -> Self {
        Self {
            store: Semaphore::new(STORE_LANES),
            extract: Semaphore::new(EXTRACTION_LANES),
            bytes: Semaphore::new(EXTRACTION_BYTES as usize),
            index: Semaphore::new(INDEX_OUTSTANDING),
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
    /// Import the paths and wait until each new publication's search outcome is
    /// known. The request keeps running if its caller stops awaiting the report.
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
                            kind: ImportFailureKind::Import,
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
                Ok((document_id, index)) => {
                    report.imported.push(ImportedFile {
                        path: path.clone(),
                        document_id,
                        duplicate: index.is_none(),
                    });
                    match index {
                        Some(ImportIndexOutcome::Failed(message)) => Some(FailedFile {
                            path,
                            message,
                            kind: ImportFailureKind::Index,
                        }),
                        None
                        | Some(ImportIndexOutcome::Searchable | ImportIndexOutcome::Superseded) => {
                            None
                        }
                    }
                }
                Err(error) => Some(FailedFile {
                    path,
                    message: error.to_string(),
                    kind: ImportFailureKind::Import,
                }),
            };
            if let Some(failure) = &failure {
                report.failed.push(failure.clone());
            }
            request.settle(failure).await;
        }
        report
    }

    async fn import_file(
        &self,
        namespace_id: NamespaceId,
        path: &Path,
        request: &ImportRequest,
        ocr: &OcrPreferences,
        cancel: &CancellationToken,
    ) -> anyhow::Result<(String, Option<ImportIndexOutcome>)> {
        let prepared = {
            let _slot = acquire(&self.imports.store, 1, cancel).await?;
            self.import_storage(cancel)
                .await?
                .prepare_import(namespace_id, path)
                .await?
        };
        let document_id = prepared.document_id.clone();
        if prepared.duplicate {
            return Ok((document_id, None));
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
            return Ok((document_id, None));
        }
        // Reserve index capacity before reading any body. Extraction and bulk
        // publication share the same lane; no parsed artifacts wait in a queue.
        let _index = acquire(&self.imports.index, 1, cancel).await?;
        let publication = {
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
            // Once publication starts, drain it through catalog, membership and
            // selection writes even if the operation is subsequently cancelled.
            self.import_storage(cancel)
                .await?
                .publish_import(namespace_id, prepared, extraction)
                .await?
        };
        drop(key);
        drop(candidate);
        let Some(revision) = publication.published_revision else {
            return Ok((document_id, None));
        };
        drop(publication.document);
        request.published().await;
        let reply = self
            .index_queue
            .enqueue_import(namespace_id, document_id.clone(), revision)
            .await;
        // Collection deletion settles the queue before removing records. On
        // global shutdown, release the caller and permit without dropping the
        // index worker's own obligation to join any already submitted write.
        let outcome = tokio::select! {
            biased;
            _ = self.local_cancel.cancelled() => ImportIndexOutcome::Superseded,
            reply = reply => reply.unwrap_or_else(|_| ImportIndexOutcome::Failed("index reconciliation ended without an outcome".to_owned())),
        };
        Ok((document_id, Some(outcome)))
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
            pipeline.progress.finish_background(&collection).await;
            result
        })
        .await?
    }

    async fn create_extraction_inner(
        &self,
        namespace_id: NamespaceId,
        document_id: &str,
        ocr: &OcrPreferences,
        cancel: &CancellationToken,
    ) -> anyhow::Result<()> {
        let (name, size) = {
            let storage = self.import_storage(cancel).await?;
            let head = storage
                .document_head(namespace_id, document_id)
                .await?
                .ok_or_else(|| {
                    anyhow::anyhow!("document {document_id} is not in this collection")
                })?;
            anyhow::ensure!(
                head.is_active(),
                "document {document_id} is not an active member"
            );
            let name = head.record.expect("active membership has a record").name;
            let size = storage
                .original_size(document_id)
                .await?
                .ok_or_else(|| anyhow::anyhow!("original {document_id} is unavailable"))?;
            (name, size)
        };
        let _extraction = self.imports.extraction(size, cancel).await?;
        let bytes = self.original_bytes(document_id, cancel).await?;
        let extraction = extract_cancellable(bytes, &name, ocr, cancel, None).await?;
        anyhow::ensure!(!cancel.is_cancelled(), "local operation cancelled");
        self.import_storage(cancel)
            .await?
            .publish_extraction(namespace_id, document_id, extraction)
            .await?;
        Ok(())
    }
}
