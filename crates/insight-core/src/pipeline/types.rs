//! Pipeline operation stages and index jobs.

use iroh_docs::NamespaceId;
use serde::{Deserialize, Serialize};

use super::index_queue::ImportReply;

/// Live operation stage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Stage {
    /// Copying an original into authoritative storage.
    Store,
    /// Local extraction and publication.
    Extract,
    /// Reconciling the selected extraction in search.
    Index,
}

impl std::fmt::Display for Stage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Stage::Store => "store",
            Stage::Extract => "extract",
            Stage::Index => "index",
        })
    }
}

/// Reconcile a source's index record with collection selection and availability.
#[derive(Debug)]
pub struct IndexJob {
    /// Collection namespace.
    pub namespace_id: NamespaceId,
    /// Original content hash.
    pub document_id: String,
    pub(super) imports: Vec<ImportReply>,
}
