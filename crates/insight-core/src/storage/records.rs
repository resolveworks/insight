//! The collection's stored records.
//!
//! One iroh-docs namespace is one collection. Within it, a document is the
//! original's blob hash, and four kinds of entry describe the collection:
//!
//! | key | value | written by |
//! | --- | --- | --- |
//! | `collection` | collection display metadata | collection editor |
//! | `doc/<id>` | name, import author and time, and active/trashed membership | import, trash, restore |
//! | `result/<id>` | `Ready { … }` or `Failed { … }` | extraction |
//! | `blob/<hash>` | a blob's bytes, referenced directly by the entry | import or extraction |
//!
//! Every mutable record is one entry, read with iroh's latest-per-key query
//! across authors: there is no app timestamp comparison and no transaction
//! spanning keys. Two peers completing the same extraction therefore leave one
//! complete `result/` record, never text from one run next to figures from
//! another.
//!
//! Blobs are referenced by `set_hash` entries rather than by hashes written
//! inside JSON, because only an entry asks iroh to sync and retain the bytes:
//! the original, the evidence and every figure each get their own `blob/`
//! entry.

use iroh_docs::AuthorId;
use serde::{Deserialize, Serialize};

use crate::extraction::{Diagnostics, FailureKind, Location, UnitSet};

/// Key for the collection's display metadata.
pub const COLLECTION_KEY: &[u8] = b"collection";

/// Prefix for document membership records.
pub const DOC_PREFIX: &str = "doc/";

/// Prefix for extraction results.
pub const RESULT_PREFIX: &str = "result/";

/// Prefix for blob references.
pub const BLOB_PREFIX: &str = "blob/";

/// Build the key for a document's membership record.
pub fn doc_key(document_id: &str) -> String {
    format!("{DOC_PREFIX}{document_id}")
}

/// Build the key for a document's extraction result.
pub fn result_key(document_id: &str) -> String {
    format!("{RESULT_PREFIX}{document_id}")
}

/// Build the key for a blob reference.
pub fn blob_key(hash: &str) -> String {
    format!("{BLOB_PREFIX}{hash}")
}

/// The document id a key names, when the key is a document or result entry.
pub fn document_id_from_key(key: &str) -> Option<&str> {
    key.strip_prefix(DOC_PREFIX)
        .or_else(|| key.strip_prefix(RESULT_PREFIX))
}

/// The blob hash a key names, when the key is a blob entry.
pub fn blob_hash_from_key(key: &str) -> Option<&str> {
    key.strip_prefix(BLOB_PREFIX)
}

/// Collection metadata stored under [`COLLECTION_KEY`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollectionMetadata {
    /// Display name.
    pub name: String,
    /// RFC 3339 creation timestamp.
    pub created_at: String,
}

/// Whether a document is a visible member of the collection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Membership {
    /// The document is visible to listings, search and research tools.
    Active,
    /// The document is retained but hidden until it is restored.
    Trashed {
        /// Author that trashed it.
        by: AuthorId,
        /// RFC 3339 time it was trashed.
        at: String,
    },
}

/// A document's membership record, stored under `doc/<id>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentRecord {
    /// The basename the original was imported under.
    pub name: String,
    /// Author that imported the original.
    pub imported_by: AuthorId,
    /// RFC 3339 import timestamp.
    pub imported_at: String,
    /// Active or trashed membership.
    pub membership: Membership,
}

impl DocumentRecord {
    /// Whether the document is an active member.
    pub fn is_active(&self) -> bool {
        matches!(self.membership, Membership::Active)
    }
}

/// A document's extraction result, stored under `result/<id>`.
///
/// The record is the whole outcome: `Ready` names the evidence blob and what
/// the extractor reported about the document's units, `Failed` names why the
/// input could not be extracted. The record's own content hash is the
/// document's evidence revision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ResultRecord {
    /// The document's evidence is published.
    Ready {
        /// Hex hash of the evidence blob.
        evidence: String,
        /// The MIME type the extractor detected for the original.
        mime: String,
        /// The document's units, when it is paginated at all.
        units: Option<UnitSet>,
    },
    /// The document's bytes could not be extracted.
    Failed {
        /// Why the input could not be extracted.
        kind: FailureKind,
        /// The extractor's message.
        message: String,
    },
}

/// The evidence projection stored in a `blob/` entry behind a `Ready` result.
///
/// This is what a reader needs and nothing more: the text verbatim, the
/// extractor's byte ranges into it, the figures it returned as blob references
/// with their media types, and the diagnostics that describe the extraction.
/// Image bytes are never stored in it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Evidence {
    /// The document's text, verbatim.
    pub text: String,
    /// The units the document is divided into, when it is paginated at all.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub units: Option<UnitSet>,
    /// The units that kept a text range.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub locations: Vec<Location>,
    /// Figures in document order, one per occurrence.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub figures: Vec<FigureRef>,
    /// How the text was produced and what could not be read.
    #[serde(default)]
    pub diagnostics: Diagnostics,
}

/// One figure occurrence in an [`Evidence`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FigureRef {
    /// Hex hash of the figure's blob.
    pub blob: String,
    /// The figure's media type.
    pub mime: String,
    /// The 1-based unit it appears on; `None` for a document-level figure.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<u32>,
}

/// What a collection knows about a document's extraction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResultState {
    /// No result has been published for the document.
    Pending,
    /// A result entry exists but its content has not arrived yet.
    Unknown {
        /// Content hash of the result entry.
        revision: String,
    },
    /// The document's evidence is published.
    Ready {
        /// Content hash of the result entry: the evidence revision.
        revision: String,
        /// Hex hash of the evidence blob.
        evidence: String,
        /// The MIME type the extractor detected for the original.
        mime: String,
        /// The document's units, when it is paginated at all.
        units: Option<UnitSet>,
    },
    /// The document's bytes could not be extracted.
    Failed {
        /// Content hash of the result entry.
        revision: String,
        /// Why the input could not be extracted.
        kind: FailureKind,
        /// The extractor's message.
        message: String,
    },
}

/// A document as the collection currently records it.
///
/// `record` is `None` when the `doc/` entry exists but its content has not
/// synced yet: membership is visible, the document is not yet readable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentHead {
    /// The original's blob hash, as a hex string.
    pub id: String,
    /// Content hash of this document's membership entry.
    ///
    /// The entry is durable whether or not its content has arrived, so this is
    /// the hash to wait for to make an unreadable document readable.
    pub membership_revision: Option<String>,
    /// Name, import author and membership, once the record's content is local.
    pub record: Option<DocumentRecord>,
    /// The document's extraction outcome.
    pub result: ResultState,
}

impl DocumentHead {
    /// Active membership, when the record's content is local.
    pub fn is_active(&self) -> bool {
        self.record.as_ref().is_some_and(DocumentRecord::is_active)
    }

    /// The content hashes this document is still waiting for.
    ///
    /// Empty when the collection's records for it are all local. A waiter
    /// groups documents by these hashes, so one content-ready event releases
    /// exactly the documents it makes readable.
    pub fn awaiting_content(&self) -> Vec<&str> {
        let mut awaited = Vec::new();
        if self.record.is_none() {
            if let Some(revision) = &self.membership_revision {
                awaited.push(revision.as_str());
            }
        }
        if let ResultState::Unknown { revision } = &self.result {
            awaited.push(revision.as_str());
        }
        awaited
    }

    /// The document's evidence revision, when a result has been published.
    pub fn revision(&self) -> Option<&str> {
        match &self.result {
            ResultState::Pending => None,
            ResultState::Unknown { revision }
            | ResultState::Ready { revision, .. }
            | ResultState::Failed { revision, .. } => Some(revision),
        }
    }

    /// The evidence blob's hash, when the result is ready.
    pub fn evidence(&self) -> Option<&str> {
        match &self.result {
            ResultState::Ready { evidence, .. } => Some(evidence),
            _ => None,
        }
    }
}
