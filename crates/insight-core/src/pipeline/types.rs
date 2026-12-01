//! Pipeline types and job definitions.

use iroh_docs::NamespaceId;
use serde::{Deserialize, Serialize};

/// Processing stage in the pipeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Stage {
    /// Storing an imported original and publishing its membership.
    Store,
    /// Extracting an accepted original's bytes.
    Extract,
    /// Bringing the search index in line with storage.
    Index,
}

impl std::fmt::Display for Stage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Stage::Store => write!(f, "store"),
            Stage::Extract => write!(f, "extract"),
            Stage::Index => write!(f, "index"),
        }
    }
}

/// Job for the extract worker.
///
/// A job means "ensure this document's extraction result exists". A document
/// that already has a result is a no-op unless the job is an explicit retry.
#[derive(Debug, Clone)]
pub struct ExtractJob {
    /// The collection the document belongs to.
    pub namespace_id: NamespaceId,
    /// The document's original hash.
    pub document_id: String,
    /// Whether a previously recorded `Failed` result may be replaced.
    pub retry_failed: bool,
}

/// Job for the index worker: bring one document's index record in line with
/// storage.
#[derive(Debug, Clone)]
pub struct IndexJob {
    /// The collection the document belongs to.
    pub namespace_id: NamespaceId,
    /// The document's original hash.
    pub document_id: String,
}
