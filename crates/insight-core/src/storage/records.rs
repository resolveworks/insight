//! The collection's stored records.
//!
//! One iroh-docs namespace is one collection. Within it, a document is the
//! original blob's hash, and four kinds of entry describe the collection:
//!
//! | key | value | written by |
//! | --- | --- | --- |
//! | `collection` | collection display metadata | collection editor |
//! | `doc/<source>` | name, import author and time, and active/trashed membership | import, trash, restore |
//! | `extraction/<source>/<root>` | a collection root, referenced directly by the entry | extraction |
//! | `selection/<source>` | the root this document presents | import, selection |
//!
//! A document's extraction is an independently immutable iroh-blobs
//! `Collection`: its root names the original bytes, the canonical content,
//! the ordered figures and the app metadata that describes them. The
//! `extraction/` entry is what retains a root and makes it discoverable to
//! peers; the mutable `selection/` entry is what the reader presents.
//!
//! Every mutable record is one entry, read with iroh's latest-per-key query
//! across authors: there is no app timestamp comparison and no transaction
//! spanning keys. Independently completed runs have distinct roots; the
//! mutable selection names exactly one of them.
//!
//! A root is referenced by a `set_hash` entry rather than by a hash written
//! inside JSON, because only an entry asks iroh to sync the content. The key
//! names both the source and the root, so reading one back validates the pair
//! instead of trusting it.

use iroh_docs::AuthorId;
use serde::{Deserialize, Serialize};

use crate::extraction::{Diagnostics, ParserProvenance};
use crate::ocr::OcrPreferences;

/// Key for the collection's display metadata.
pub const COLLECTION_KEY: &[u8] = b"collection";

/// Prefix for document membership records.
pub const DOC_PREFIX: &str = "doc/";

/// Prefix for extraction catalog entries.
pub const EXTRACTION_PREFIX: &str = "extraction/";

/// Prefix for the mutable selection record.
pub const SELECTION_PREFIX: &str = "selection/";

/// Build the key for a document's membership record.
pub fn doc_key(document_id: &str) -> String {
    format!("{DOC_PREFIX}{document_id}")
}

/// Build the key for one extraction root of a source.
pub fn extraction_key(source: &str, root: &str) -> String {
    format!("{EXTRACTION_PREFIX}{source}/{root}")
}

/// Build the key for a document's selection.
pub fn selection_key(source: &str) -> String {
    format!("{SELECTION_PREFIX}{source}")
}

/// The document id a key names, when the key is a membership or selection
/// entry.
pub fn document_id_from_key(key: &str) -> Option<&str> {
    key.strip_prefix(DOC_PREFIX)
        .or_else(|| key.strip_prefix(SELECTION_PREFIX))
}

/// The source and root an extraction key names, when it is one.
///
/// The key is `extraction/<source>/<root>`: exactly two path segments after the
/// prefix, neither empty.
pub fn extraction_key_parts(key: &str) -> Option<(&str, &str)> {
    let rest = key.strip_prefix(EXTRACTION_PREFIX)?;
    let (source, root) = rest.split_once('/')?;
    if source.is_empty() || root.is_empty() || root.contains('/') {
        return None;
    }
    Some((source, root))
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

/// A document's current extraction choice, stored under `selection/<id>`.
///
/// The root names an immutable extraction collection; the media type is the one
/// that collection's metadata records, carried here so a listing can report it
/// without opening the collection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SelectionRecord {
    /// Hex hash of the selected extraction collection's root.
    pub root: String,
    /// The MIME type the extractor detected for the original.
    pub mime: String,
}

/// The app metadata stored inside an extraction collection.
///
/// It names the source the collection belongs to, the parser that produced it,
/// and the ordered figures. The content itself lives beside it as named
/// collection entries, not inside this record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactMetadata {
    /// Hex hash of the original the extraction read.
    pub source: String,
    /// When this extraction run completed.
    ///
    /// Two runs with the same source, parser and output are still separate
    /// artifacts: this timestamp makes each independently identifiable instead
    /// of assuming a source/recipe identity.
    pub created_at: String,
    /// The parser's identity, version and configuration.
    pub parser: ParserProvenance,
    /// The MIME type the extractor detected for the original.
    pub mime: String,
    /// How the text was produced and what could not be read.
    #[serde(default)]
    pub diagnostics: Diagnostics,
    /// Figures in occurrence order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub figures: Vec<FigureMeta>,
}

/// One cataloged revision and its metadata when the artifact is local.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ExtractionVersion {
    /// Exact retained artifact root.
    pub revision: String,
    /// Whether this revision is selected for search and research.
    pub current: bool,
    /// Whether the complete artifact is locally available.
    pub available: bool,
    /// Time the result was stored, or absent while syncing.
    pub created_at: Option<String>,
    /// OCR settings requested by the run, or absent while syncing.
    pub ocr: Option<OcrPreferences>,
}

/// One figure's name and media type inside an extraction collection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FigureMeta {
    /// The collection entry name holding the figure's bytes.
    pub name: String,
    /// The figure's media type.
    pub mime: String,
}

/// The evidence projection read from an extraction collection.
///
/// This is what a reader needs and nothing more: the text verbatim, the
/// figures it returned as blob references with their media types, and the
/// diagnostics that describe the extraction. Image bytes are never stored in it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Evidence {
    /// The document's text, verbatim.
    pub text: String,
    /// Figures in occurrence order.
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
}

/// What a collection knows about a document's selected extraction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResultState {
    /// The document has no selection.
    Pending,
    /// A selection entry exists but its content has not arrived yet.
    Unknown {
        /// Content hash of the selection entry.
        revision: String,
    },
    /// The document's selection names a complete extraction collection.
    Ready {
        /// Root hash of the selected extraction collection.
        revision: String,
        /// The MIME type the extractor detected for the original.
        mime: String,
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
    /// The document's selected extraction.
    pub result: ResultState,
}

impl DocumentHead {
    /// Active membership, when the record's content is local.
    pub fn is_active(&self) -> bool {
        self.record.as_ref().is_some_and(DocumentRecord::is_active)
    }

    /// The document's selected extraction root, when a selection is readable.
    pub fn revision(&self) -> Option<&str> {
        match &self.result {
            ResultState::Pending => None,
            ResultState::Unknown { revision } => Some(revision),
            ResultState::Ready { revision, .. } => Some(revision),
        }
    }
}
