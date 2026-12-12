//! Request-scoped document actions. Preview counts are advisory; execution
//! checks the current iroh records and reports one outcome per distinct ID.

use std::collections::HashSet;
use std::sync::Arc;

use futures::{stream, StreamExt};
use iroh_docs::NamespaceId;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::ocr::OcrPreferences;

use super::{imports::LOOK_AHEAD, Pipeline};

// A batch uses one replica handle and one catalog commit per chunk. Keep both
// the storage mutation lock and the index lane available between chunks.
const TRASH_CHUNK: usize = 128;

/// The action whose eligibility is being previewed.
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BatchAction {
    /// Hide active members.
    Trash,
    /// Extract complete local originals of active members.
    Reextract,
}

/// Current eligibility, without committing to any action.
#[derive(Debug, Serialize)]
pub struct BatchPreview {
    /// Distinct requested IDs, including those not currently eligible.
    pub selected: usize,
    /// IDs whose current storage state allows the action.
    pub eligible: usize,
}

/// Outcomes for the distinct requested IDs, after execution settles.
#[derive(Debug, Default, Serialize)]
pub struct BatchReport {
    /// Successfully committed to collection storage.
    pub completed: usize,
    /// Not eligible at execution time.
    pub skipped: usize,
    /// The action encountered an error or was cancelled.
    pub failed: usize,
}

impl BatchReport {
    fn record(&mut self, namespace_id: NamespaceId, id: &str, result: anyhow::Result<bool>) {
        match result {
            Ok(true) => self.completed += 1,
            Ok(false) => self.skipped += 1,
            Err(error) => {
                self.failed += 1;
                tracing::error!(%namespace_id, document_id = id, error = %format_args!("{error:#}"), "Document batch item failed");
            }
        }
    }
}

impl Pipeline {
    /// Count eligible documents using iroh membership and original status, not
    /// the disposable catalog or the selected extraction.
    pub async fn preview_document_batch(
        &self,
        namespace_id: NamespaceId,
        document_ids: Vec<String>,
        action: BatchAction,
    ) -> anyhow::Result<BatchPreview> {
        let ids: HashSet<_> = document_ids.into_iter().collect();
        let selected = ids.len();
        let eligible = self
            .storage
            .read()
            .await
            .count_eligible_members(namespace_id, ids, matches!(action, BatchAction::Reextract))
            .await?;
        Ok(BatchPreview { selected, eligible })
    }

    /// Trash currently active members and refresh their catalog rows before
    /// returning. Lost catalog writes do not undo a membership change.
    pub async fn trash_documents(
        self: &Arc<Self>,
        namespace_id: NamespaceId,
        document_ids: Vec<String>,
    ) -> anyhow::Result<BatchReport> {
        let operation = self.operations.enter(namespace_id)?;
        let pipeline = self.clone();
        Ok(tokio::spawn(async move {
            pipeline
                .run_trash_batch(namespace_id, document_ids, operation.cancel())
                .await
        })
        .await?)
    }

    async fn run_trash_batch(
        &self,
        namespace_id: NamespaceId,
        document_ids: Vec<String>,
        cancel: &CancellationToken,
    ) -> BatchReport {
        let unique: HashSet<_> = document_ids.into_iter().collect();
        let ids: Vec<_> = unique.iter().map(String::as_str).collect();
        let mut report = BatchReport::default();
        for chunk in ids.chunks(TRASH_CHUNK) {
            if cancel.is_cancelled() {
                report.failed = ids.len() - report.completed - report.skipped;
                break;
            }
            let outcomes = self
                .storage
                .read()
                .await
                .trash_members(namespace_id, chunk)
                .await;
            match outcomes {
                Ok(outcomes) => {
                    let mut changed = Vec::new();
                    for (&id, result) in chunk.iter().zip(outcomes) {
                        if matches!(result, Ok(true)) {
                            changed.push(id);
                        }
                        report.record(namespace_id, id, result);
                    }
                    self.update_membership_catalog(namespace_id, &changed).await;
                }
                Err(error) => {
                    report.failed += chunk.len();
                    tracing::error!(%namespace_id, error = %format_args!("{error:#}"), "Opening collection for batch trash failed");
                }
            }
        }
        report
    }

    /// Run extraction with one preferences snapshot and shared pipeline
    /// admission. Publishing a new run does not change the selection.
    pub async fn reextract_documents(
        self: &Arc<Self>,
        namespace_id: NamespaceId,
        document_ids: Vec<String>,
        preferences: OcrPreferences,
    ) -> anyhow::Result<BatchReport> {
        preferences.validate()?;
        let operation = self.operations.enter(namespace_id)?;
        let pipeline = self.clone();
        Ok(tokio::spawn(async move {
            let ids: HashSet<_> = document_ids.into_iter().collect();
            let mut report = BatchReport::default();
            if ids.is_empty() {
                return report;
            }
            let collection = namespace_id.to_string();
            pipeline.progress.add_background(&collection).await;
            let work = stream::iter(ids)
                .map(|id: String| {
                    let (pipeline, preferences, cancel) =
                        (&pipeline, &preferences, operation.cancel());
                    async move {
                        let result = pipeline
                            .create_extraction_inner(namespace_id, &id, preferences, cancel)
                            .await;
                        (id, result)
                    }
                })
                .buffer_unordered(LOOK_AHEAD);
            tokio::pin!(work);
            while let Some((id, result)) = work.next().await {
                report.record(namespace_id, &id, result);
            }
            pipeline.progress.finish_background(&collection).await;
            report
        })
        .await?)
    }
}
