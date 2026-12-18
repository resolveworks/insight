//! Bounded imports and re-extractions. Each request uses shared admission
//! for Iroh adds and extraction/publication.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as SyncMutex, Weak};

use anyhow::Context;
use futures::{stream, StreamExt};
use iroh_docs::NamespaceId;
use tokio::sync::{Mutex, Semaphore, SemaphorePermit};
use tokio_util::sync::CancellationToken;

use crate::extraction::{extract, Extraction};
use crate::ocr::OcrPreferences;
use crate::storage::ImportOutcome;

use super::progress::{ExtractionKind, ExtractionOutcome, ExtractionRequest};
use super::Pipeline;

// Xberg parallelizes inside a document, and milli also needs CPU. Limit both
// the number of parsers and the original bytes they can load. A larger original
// takes the entire byte budget, rather than being rejected.
const STORE_LANES: usize = 2;
const EXTRACTION_LANES: usize = 2;
const EXTRACTION_BYTES: u32 = 128 * 1024 * 1024;
// One request can feed every stage, but cannot line up its whole path list
// ahead of another request on the fair Tokio semaphores.
const LOOK_AHEAD: usize = EXTRACTION_LANES + STORE_LANES;

/// One file that could not be imported.
#[derive(Debug, Clone)]
pub struct FailedFile {
    /// Failed path.
    pub path: PathBuf,
    /// Failure explanation.
    pub message: String,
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

// Cancel before starting storage work, not while awaiting it. The local
// operation stays registered until the started Iroh work has settled.
fn check_cancelled(cancel: &CancellationToken) -> anyhow::Result<()> {
    anyhow::ensure!(!cancel.is_cancelled(), "local operation cancelled");
    Ok(())
}

enum Source {
    File(PathBuf),
    Document(String),
}

impl ExtractionRequest {
    async fn read(
        &self,
        bytes: Vec<u8>,
        name: &str,
        ocr: &OcrPreferences,
        cancel: &CancellationToken,
    ) -> anyhow::Result<Extraction> {
        let reading = self.reading(name.to_owned()).await;
        let extraction = extract(bytes, name, ocr, cancel, reading.page_counter()).await?;
        check_cancelled(cancel)?;
        Ok(extraction)
    }
}

impl Pipeline {
    /// Import files and await their settlement, not background indexing.
    ///
    /// Admission and setup errors are returned; per-file failures are retained in
    /// collection progress. Dropping this future does not cancel admitted work.
    pub async fn import_files(
        self: &Arc<Self>,
        namespace_id: NamespaceId,
        paths: Vec<PathBuf>,
    ) -> anyhow::Result<()> {
        if paths.is_empty() {
            return Ok(());
        }
        self.run_extractions(
            namespace_id,
            ExtractionKind::Import,
            paths.into_iter().map(Source::File),
            self.ocr_preferences()?,
        )
        .await
        .map(|_| ())
    }

    /// Make each successful re-extraction main, retaining earlier extractions.
    /// Returns the published revision for a single distinct document, if successful.
    /// Per-document failures and skips are retained in collection progress.
    pub async fn reextract_documents(
        self: &Arc<Self>,
        namespace_id: NamespaceId,
        document_ids: Vec<String>,
        preferences: OcrPreferences,
    ) -> anyhow::Result<Option<String>> {
        preferences.validate()?;
        let ids: HashSet<_> = document_ids.into_iter().collect();
        if ids.is_empty() {
            return Ok(None);
        }
        self.run_extractions(
            namespace_id,
            ExtractionKind::Reextraction,
            ids.into_iter().map(Source::Document),
            preferences,
        )
        .await
    }

    async fn run_extractions(
        self: &Arc<Self>,
        namespace_id: NamespaceId,
        kind: ExtractionKind,
        sources: impl ExactSizeIterator<Item = Source> + Send + 'static,
        ocr: OcrPreferences,
    ) -> anyhow::Result<Option<String>> {
        let operation = self.operations.enter(namespace_id)?;
        let request = self
            .progress
            .begin(&namespace_id.to_string(), kind, sources.len())
            .await;
        let pipeline = self.clone();
        // One owner per invocation, not one task per item. Holding admission
        // here also shields a started publication from a dropped caller.
        tokio::spawn(async move {
            let single = sources.len() == 1;
            let mut revision = None;
            let work = stream::iter(sources)
                .map(|source| {
                    pipeline.extract_source(
                        namespace_id,
                        source,
                        &request,
                        &ocr,
                        operation.cancel(),
                    )
                })
                .buffer_unordered(LOOK_AHEAD);
            tokio::pin!(work);
            while let Some(result) = work.next().await {
                if single {
                    revision = result;
                }
            }
            pipeline.index_queue.content_changed().await;
            revision
        })
        .await
        .map_err(Into::into)
    }

    async fn extract_source(
        &self,
        namespace_id: NamespaceId,
        source: Source,
        request: &ExtractionRequest,
        ocr: &OcrPreferences,
        cancel: &CancellationToken,
    ) -> Option<String> {
        let (outcome, revision) = match source {
            Source::File(path) => match self
                .import_file(namespace_id, &path, request, ocr, cancel)
                .await
            {
                Ok(()) => (ExtractionOutcome::Completed, None),
                Err(error) => (
                    ExtractionOutcome::ImportFailed(FailedFile {
                        path,
                        message: error.to_string(),
                    }),
                    None,
                ),
            },
            Source::Document(id) => match self
                .reextract_document(namespace_id, &id, request, ocr, cancel)
                .await
            {
                Ok(Some(revision)) => (ExtractionOutcome::Completed, Some(revision)),
                Ok(None) => (ExtractionOutcome::Skipped, None),
                Err(error) => (
                    ExtractionOutcome::ReextractionFailed(error.to_string()),
                    None,
                ),
            },
        };
        request.settle(outcome).await;
        revision
    }

    async fn import_file(
        &self,
        namespace_id: NamespaceId,
        path: &Path,
        request: &ExtractionRequest,
        ocr: &OcrPreferences,
        cancel: &CancellationToken,
    ) -> anyhow::Result<()> {
        let prepared = {
            let _slot = acquire(&self.imports.store, 1, cancel).await?;
            check_cancelled(cancel)?;
            self.storage.prepare_import(namespace_id, path).await?
        };
        if prepared.duplicate {
            return Ok(());
        }
        let document_id = prepared.document_id.clone();

        let candidate = self.imports.candidate(namespace_id, &document_id);
        let key = tokio::select! {
            biased;
            _ = cancel.cancelled() => anyhow::bail!("local operation cancelled"),
            key = candidate.lane.as_ref().expect("live import candidate").lock() => key,
        };
        check_cancelled(cancel)?;
        if self
            .storage
            .has_document_member(namespace_id, &document_id)
            .await?
        {
            return Ok(());
        }
        // Extraction and bulk publication share the same lane; no parsed
        // artifacts wait in a queue.
        let outcome = {
            let _extraction = self.imports.extraction(prepared.size, cancel).await?;
            let bytes = self.original_bytes(&document_id, cancel).await?;
            let extraction = request.read(bytes, &prepared.name, ocr, cancel).await?;
            // Once publication starts, drain it through catalog, selection and
            // membership writes even if the operation is subsequently cancelled.
            self.storage
                .publish_import(namespace_id, prepared, extraction)
                .await?
        };
        drop(key);
        drop(candidate);
        if outcome == ImportOutcome::Published {
            self.index_queue.enqueue(namespace_id, document_id).await;
        }
        Ok(())
    }

    async fn original_bytes(
        &self,
        document_id: &str,
        cancel: &CancellationToken,
    ) -> anyhow::Result<Vec<u8>> {
        check_cancelled(cancel)?;
        self.storage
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

    /// Return the new revision, or None if the document is no longer eligible.
    async fn reextract_document(
        &self,
        namespace_id: NamespaceId,
        document_id: &str,
        request: &ExtractionRequest,
        ocr: &OcrPreferences,
        cancel: &CancellationToken,
    ) -> anyhow::Result<Option<String>> {
        check_cancelled(cancel)?;
        if self
            .storage
            .active_document(namespace_id, document_id)
            .await?
            .is_none()
        {
            return Ok(None);
        }
        let Some(size) = self.storage.original_size(document_id).await? else {
            return Ok(None);
        };
        let _extraction = self.imports.extraction(size, cancel).await?;
        // Admission may wait behind other work. Check again at the point
        // of use, without requiring the selected extraction to be local.
        check_cancelled(cancel)?;
        let Some(record) = self
            .storage
            .active_document(namespace_id, document_id)
            .await?
        else {
            return Ok(None);
        };
        let Some(bytes) = self.storage.blob(document_id).await? else {
            return Ok(None);
        };
        let extraction = request.read(bytes, &record.name, ocr, cancel).await?;
        let revision = self
            .storage
            .publish_extraction(namespace_id, document_id, extraction)
            .await?;
        self.select_and_enqueue(namespace_id, document_id, &revision)
            .await?;
        Ok(Some(revision))
    }
}
