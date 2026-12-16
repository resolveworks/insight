//! Request-scoped document actions check current iroh records and report one
//! outcome per distinct ID.

use std::collections::HashSet;
use std::sync::Arc;

use futures::{stream, StreamExt};
use iroh_docs::NamespaceId;
use serde::Serialize;
use tokio_util::sync::CancellationToken;

use crate::ocr::OcrPreferences;
use crate::storage::MembershipChange;

use super::{imports::LOOK_AHEAD, Pipeline};

// A batch uses one replica handle and one catalog commit per chunk. Keep both
// the storage mutation lock and the index lane available between chunks.
const MEMBERSHIP_CHUNK: usize = 128;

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
    fn log_outcome(&self, action: &str) {
        log::info!(
            "Batch {action} finished: completed={}, skipped={}, failed={}",
            self.completed,
            self.skipped,
            self.failed
        );
    }

    fn record(&mut self, result: anyhow::Result<bool>) {
        match result {
            Ok(true) => self.completed += 1,
            Ok(false) => self.skipped += 1,
            Err(_) => self.failed += 1,
        }
    }
}

impl Pipeline {
    /// Trash currently active members and refresh their catalog rows before
    /// returning. Lost catalog writes do not undo a membership change.
    pub async fn trash_documents(
        self: &Arc<Self>,
        namespace_id: NamespaceId,
        document_ids: Vec<String>,
    ) -> anyhow::Result<BatchReport> {
        self.change_membership_batch(namespace_id, document_ids, MembershipChange::Trash)
            .await
    }

    /// Restore currently trashed members and refresh their catalog rows without
    /// extracting anything or changing the selected extraction.
    pub async fn restore_documents(
        self: &Arc<Self>,
        namespace_id: NamespaceId,
        document_ids: Vec<String>,
    ) -> anyhow::Result<BatchReport> {
        self.change_membership_batch(namespace_id, document_ids, MembershipChange::Restore)
            .await
    }

    async fn change_membership_batch(
        self: &Arc<Self>,
        namespace_id: NamespaceId,
        document_ids: Vec<String>,
        change: MembershipChange,
    ) -> anyhow::Result<BatchReport> {
        let operation = self.operations.enter(namespace_id)?;
        let pipeline = self.clone();
        Ok(tokio::spawn(async move {
            pipeline
                .run_membership_batch(namespace_id, document_ids, change, operation.cancel())
                .await
        })
        .await?)
    }

    async fn run_membership_batch(
        &self,
        namespace_id: NamespaceId,
        document_ids: Vec<String>,
        change: MembershipChange,
        cancel: &CancellationToken,
    ) -> BatchReport {
        let unique: HashSet<_> = document_ids.into_iter().collect();
        let ids: Vec<_> = unique.iter().map(String::as_str).collect();
        let mut report = BatchReport::default();
        for chunk in ids.chunks(MEMBERSHIP_CHUNK) {
            if cancel.is_cancelled() {
                report.failed = ids.len() - report.completed - report.skipped;
                break;
            }
            let outcomes = self
                .storage
                .change_members(namespace_id, chunk, change)
                .await;
            match outcomes {
                Ok(outcomes) => {
                    let mut changed = Vec::new();
                    for (&id, result) in chunk.iter().zip(outcomes) {
                        if matches!(result, Ok(true)) {
                            changed.push(id);
                        }
                        report.record(result);
                    }
                    self.update_membership_catalog(namespace_id, &changed).await;
                }
                Err(_) => report.failed += chunk.len(),
            }
        }
        self.index_queue.content_changed().await;
        report.log_outcome(match change {
            MembershipChange::Trash => "trash",
            MembershipChange::Restore => "restore",
        });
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
                        pipeline
                            .create_extraction_inner(namespace_id, &id, preferences, cancel)
                            .await
                    }
                })
                .buffer_unordered(LOOK_AHEAD);
            tokio::pin!(work);
            while let Some(result) = work.next().await {
                report.record(result);
            }
            report.log_outcome("re-extraction");
            pipeline.index_queue.content_changed().await;
            pipeline.progress.finish_background(&collection).await;
            report
        })
        .await?)
    }
}
