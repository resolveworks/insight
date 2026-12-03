//! Pipeline index jobs.

use iroh_docs::NamespaceId;

use super::index_queue::ImportReply;

/// Reconcile a source's index record with collection selection and availability.
#[derive(Debug)]
pub struct IndexJob {
    /// Collection namespace.
    pub namespace_id: NamespaceId,
    /// Original content hash.
    pub document_id: String,
    pub(super) imports: Vec<ImportReply>,
}
