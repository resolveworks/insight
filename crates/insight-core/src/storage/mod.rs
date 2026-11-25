mod sharing;

use std::collections::{BTreeMap, HashMap};
use std::fs::OpenOptions;
use std::io::{ErrorKind, Write};
use std::path::Path;

use anyhow::{Context, Result};
use futures::{Stream, StreamExt};
use iroh::protocol::Router;
use iroh::{Endpoint, RelayMode, SecretKey};
use iroh_blobs::store::fs::FsStore;
use iroh_blobs::Hash;
use iroh_blobs::{BlobsProtocol, ALPN as BLOBS_ALPN};
use iroh_docs::api::protocol::{AddrInfoOptions, ShareMode};
use iroh_docs::api::DocsApi;
pub use iroh_docs::engine::LiveEvent;
use iroh_docs::net::ALPN as DOCS_ALPN;
use iroh_docs::protocol::Docs;
use iroh_docs::store::Query;
use iroh_docs::{AuthorId, DocTicket, Entry, NamespaceId};
use iroh_gossip::net::{Gossip, GOSSIP_ALPN};
use serde::{Deserialize, Serialize};

use crate::text::{Extraction, ParserId};

pub use sharing::{
    CollectionSharingStatus, LastSyncSummary, SharingNetwork, SharingStatusError, SharingTracker,
};

// =============================================================================
// Key Structure Constants
// =============================================================================
//
// Entries follow the pattern: files/{blob_id}/{part}
// where part is one of: meta, state, source, mime, extractions/{parser}.
// A document's id is the BLAKE3 hash iroh computed for its source blob.
// Linked resources use the same source and extraction slots without meta or
// state entries, so they sync but never appear as top-level documents.

/// Key for collection metadata
pub const COLLECTION_KEY: &[u8] = b"_collection";

/// Prefix for all document entries
const FILES_PREFIX: &str = "files/";

/// Suffix for document metadata entries
const META_SUFFIX: &str = "/meta";

/// Suffix for document lifecycle state entries
const STATE_SUFFIX: &str = "/state";

/// Suffix for document source file entries
const SOURCE_SUFFIX: &str = "/source";

/// Suffix for a linked resource's MIME type entry
const MIME_SUFFIX: &str = "/mime";

/// Segment for a document's extraction entries
const EXTRACTIONS_SEGMENT: &str = "/extractions/";

/// Build the key for a document's metadata entry
#[inline]
pub fn doc_meta_key(doc_id: &str) -> String {
    format!("{}{}{}", FILES_PREFIX, doc_id, META_SUFFIX)
}

/// Build the key for a document's lifecycle state entry
#[inline]
pub fn doc_state_key(doc_id: &str) -> String {
    format!("{}{}{}", FILES_PREFIX, doc_id, STATE_SUFFIX)
}

/// Build the key for a document's source file entry
#[inline]
pub fn doc_source_key(doc_id: &str) -> String {
    format!("{}{}{}", FILES_PREFIX, doc_id, SOURCE_SUFFIX)
}

/// Build the key for one of a document's extraction entries
#[inline]
pub fn doc_extraction_key(doc_id: &str, parser: &ParserId) -> String {
    format!(
        "{}{}{}{}",
        FILES_PREFIX, doc_id, EXTRACTIONS_SEGMENT, parser.name
    )
}

/// Build the key for a linked resource's MIME type entry.
#[inline]
fn resource_mime_key(blob_id: &str) -> String {
    format!("{}{}{}", FILES_PREFIX, blob_id, MIME_SUFFIX)
}

/// Check if a key is a document metadata entry
#[inline]
pub fn is_doc_meta_key(key: &str) -> bool {
    key.starts_with(FILES_PREFIX) && key.ends_with(META_SUFFIX)
}

/// Extract the document ID from a files/{id}/meta key
#[inline]
pub fn extract_doc_id(key: &str) -> Option<&str> {
    key.strip_prefix(FILES_PREFIX)
        .and_then(|s| s.strip_suffix(META_SUFFIX))
}

// =============================================================================
// Data Structures
// =============================================================================

/// Collection metadata stored in iroh-docs under `_collection` key
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CollectionMetadata {
    pub name: String,
    pub created_at: String,
}

/// Document metadata stored in iroh-docs under `files/{id}/meta` key
///
/// The actual content is stored in separate entries:
/// - `files/{id}/source` - original file bytes (PDF, etc.)
/// - `files/{id}/extractions/{parser}` - the latest extraction per parser
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DocumentMetadata {
    pub id: String,
    pub name: String,
    /// MIME type or file extension (e.g., "application/pdf", "pdf")
    #[serde(default = "default_file_type")]
    pub file_type: String,
    pub tags: Vec<String>,
    pub created_at: String,
}

fn default_file_type() -> String {
    "application/pdf".to_string()
}

/// Lifecycle state stored in iroh-docs under `files/{id}/state`.
///
/// Lifecycle is separate from metadata so a stale metadata write cannot
/// change whether a document is visible. A document with no state entry is
/// not active.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum DocumentState {
    /// The document is visible to listings, extraction and chat.
    Active,
    /// The document is retained but hidden until it is undeleted.
    Deleted {
        /// Author that performed the deletion.
        deleted_by: AuthorId,
        /// RFC 3339 deletion timestamp.
        deleted_at: String,
    },
}

/// A deleted document as exposed by [`Storage::list_deleted_documents`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeletedDocument {
    /// Metadata retained from before the deletion.
    pub metadata: DocumentMetadata,
    /// Author that performed the deletion.
    pub deleted_by: AuthorId,
    /// RFC 3339 deletion timestamp.
    pub deleted_at: String,
}

/// Latest entries for one blob, collected from a single snapshot scan.
#[derive(Debug, Default)]
struct DocumentEntries {
    meta: Option<Entry>,
    state: Option<Entry>,
    source: Option<Entry>,
    mime: Option<Entry>,
    extractions: BTreeMap<String, Entry>,
}

impl DocumentEntries {
    fn latest_extraction(&self) -> Option<&Entry> {
        self.extractions
            .values()
            .max_by(|a, b| (a.timestamp(), a.key()).cmp(&(b.timestamp(), b.key())))
    }
}

/// The latest extraction of a blob and the content hash it was read from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LatestExtraction {
    /// The extraction record's content hash.
    pub hash: iroh_blobs::Hash,
    /// The extraction record.
    pub extraction: Extraction,
}

/// Outcome of committing a blob's extraction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommitOutcome {
    /// The extraction was written.
    Written,
    /// Neither an active document nor a registered resource exists for the blob.
    DocumentGone,
}

/// Storage layer using iroh for P2P content-addressed storage
///
/// Uses iroh_docs::Engine via the Docs protocol wrapper for native event subscriptions.
/// This enables subscribing to LiveEvent (InsertLocal, InsertRemote) for reactive indexing.
pub struct Storage {
    /// Content-addressed blob storage (PDFs, extracted text)
    pub blobs: FsStore,
    /// Docs protocol wrapper containing the Engine
    docs: Docs,
    /// Gossip protocol for pub/sub (used for P2P sync)
    #[allow(dead_code)]
    gossip: Gossip,
    /// Router for accepting incoming protocol connections
    #[allow(dead_code)]
    router: Router,
    /// Default author ID for this node
    author_id: AuthorId,
    /// Serializes document mutations that must observe one consistent state:
    /// extraction commits and document deletion.
    document_mutations: tokio::sync::Mutex<()>,
    /// Live sharing state fed by the collection watcher.
    sharing: SharingTracker,
}

/// Load the endpoint identity from `<path>/endpoint.key`, creating it on
/// first open.
fn load_or_create_endpoint_key(path: &Path) -> Result<SecretKey> {
    let key_path = path.join("endpoint.key");
    match std::fs::read(&key_path) {
        Ok(bytes) => parse_endpoint_key(&bytes, &key_path),
        Err(err) if err.kind() == ErrorKind::NotFound => {
            let key = SecretKey::generate();
            write_endpoint_key(&key_path, &key)
                .with_context(|| format!("Failed to write endpoint key {}", key_path.display()))?;
            Ok(key)
        }
        Err(err) => {
            Err(err).with_context(|| format!("Failed to read endpoint key {}", key_path.display()))
        }
    }
}

/// Write a new endpoint identity, refusing to overwrite an existing one.
fn write_endpoint_key(key_path: &Path, key: &SecretKey) -> std::io::Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(key_path)?;
    file.write_all(&key.to_bytes())?;
    file.sync_all()
}

fn parse_endpoint_key(bytes: &[u8], key_path: &Path) -> Result<SecretKey> {
    let bytes: [u8; 32] = bytes.try_into().map_err(|_| {
        anyhow::anyhow!(
            "Endpoint key {} is {} bytes, expected 32",
            key_path.display(),
            bytes.len()
        )
    })?;
    Ok(SecretKey::from_bytes(&bytes))
}

impl Storage {
    /// Initialize storage at the given path
    ///
    /// Sets up the iroh networking stack (local-only mode) and spawns the docs Engine.
    pub async fn open(path: &Path) -> Result<Self> {
        std::fs::create_dir_all(path)?;

        let blobs_path = path.join("blobs");
        let docs_path = path.join("docs");

        // Ensure docs directory exists (required by Docs::persistent)
        std::fs::create_dir_all(&docs_path)?;

        // Create blob store
        let blobs = FsStore::load(&blobs_path)
            .await
            .context("Failed to open blob store")?;

        // Create endpoint with relay servers for P2P connectivity, using the
        // node's persisted identity so peers see the same node across restarts.
        let secret_key = load_or_create_endpoint_key(path)?;
        let endpoint = Endpoint::builder(iroh::endpoint::presets::N0)
            .secret_key(secret_key)
            .relay_mode(RelayMode::Default)
            .bind()
            .await
            .context("Failed to create endpoint")?;

        // Create gossip protocol
        let gossip = Gossip::builder().spawn(endpoint.clone());

        // Create docs with Engine - uses the blobs api::Store (via Deref)
        let blobs_api = (*blobs).clone();
        let docs = Docs::persistent(docs_path)
            .spawn(endpoint.clone(), blobs_api.clone(), gossip.clone())
            .await
            .context("Failed to spawn docs engine")?;

        // Create blobs protocol handler for serving blob requests
        let blobs_protocol = BlobsProtocol::new(&blobs_api, None);

        // Create router to accept incoming connections for our protocols
        // This is critical for P2P sync - without it, peers can discover us
        // but can't establish protocol-level connections
        let router = Router::builder(endpoint.clone())
            .accept(BLOBS_ALPN, blobs_protocol)
            .accept(DOCS_ALPN, docs.clone())
            .accept(GOSSIP_ALPN, gossip.clone())
            .spawn();

        // Get or create default author
        let author_id = docs.author_default().await?;

        // Log node info for debugging connectivity
        let addr = endpoint.addr();
        tracing::info!(
            "Storage opened at {:?}, author: {}, node_id: {}, addrs: {:?}",
            path,
            author_id.fmt_short(),
            addr.id.fmt_short(),
            addr.addrs
        );

        Ok(Self {
            blobs,
            docs,
            gossip,
            router,
            author_id,
            document_mutations: tokio::sync::Mutex::new(()),
            sharing: SharingTracker::new(),
        })
    }

    /// Get the default author ID for this node
    pub fn author_id(&self) -> AuthorId {
        self.author_id
    }

    /// Get the docs API for direct access
    pub fn docs(&self) -> &DocsApi {
        self.docs.api()
    }

    /// Live sharing state for the collection watcher to update.
    pub fn sharing(&self) -> &SharingTracker {
        &self.sharing
    }

    /// Read one collection's current sharing status.
    ///
    /// Capability, sync readiness and known peers come from iroh-docs; network
    /// reachability comes from the endpoint's home relays; connected peers and
    /// the last sync come from the live sharing tracker.
    pub async fn collection_sharing_status(
        &self,
        namespace_id: NamespaceId,
    ) -> Result<CollectionSharingStatus> {
        let doc = self
            .docs
            .api()
            .open(namespace_id)
            .await?
            .ok_or(SharingStatusError::CollectionNotFound(namespace_id))?;
        let sync_running = doc.status().await?.sync;
        let known_peers = doc.get_sync_peers().await?.map_or(0, |peers| peers.len());
        doc.close().await?;

        let (connected_peers, last_sync) = self.sharing.snapshot(namespace_id).await;

        Ok(CollectionSharingStatus {
            sync_running,
            network: self.sharing_network(),
            connected_peers,
            known_peers,
            last_sync,
        })
    }

    /// Watch this endpoint's home relay connection state.
    pub(crate) fn home_relay_status(
        &self,
    ) -> impl iroh::Watcher<Value = Vec<iroh::endpoint::RelayStatus>> + use<> {
        self.router.endpoint().home_relay_status()
    }

    /// Classify home relay reachability.
    fn sharing_network(&self) -> SharingNetwork {
        use iroh::Watcher;

        let relays = self.router.endpoint().home_relay_status().get();
        if relays.iter().any(|relay| relay.is_connected()) {
            SharingNetwork::Online
        } else if relays
            .iter()
            .any(|relay| relay.last_error().is_some() || relay.auth_denied_reason().is_some())
        {
            SharingNetwork::Offline
        } else {
            SharingNetwork::Connecting
        }
    }

    /// Store bytes in blob storage and return the hash
    /// Creates a permanent tag to prevent garbage collection
    pub async fn store_blob(&self, data: &[u8]) -> Result<Hash> {
        // add_slice returns a TempTag that will keep the blob alive
        let tag = self.blobs.add_slice(data).await?;
        let hash = tag.hash;

        // Create a permanent tag so the blob isn't garbage collected
        // Use the hash hex as the tag name
        self.blobs
            .tags()
            .set(hash.to_string(), tag.hash_and_format())
            .await?;

        Ok(hash)
    }

    /// Get bytes from blob storage by hash
    pub async fn get_blob(&self, hash: &Hash) -> Result<Option<Vec<u8>>> {
        // Check if blob exists and is complete
        if !self.blobs.has(*hash).await? {
            return Ok(None);
        }

        // get_bytes returns the full blob content
        let bytes = self.blobs.get_bytes(*hash).await?;
        Ok(Some(bytes.to_vec()))
    }

    /// Create a new collection (namespace) with the given name
    pub async fn create_collection(&self, name: &str) -> Result<(NamespaceId, CollectionMetadata)> {
        let metadata = CollectionMetadata {
            name: name.to_string(),
            created_at: chrono::Utc::now().to_rfc3339(),
        };

        // Create new document (namespace)
        let doc = self.docs.api().create().await?;
        let namespace_id = doc.id();

        // Store metadata in blob storage first
        let metadata_bytes = serde_json::to_vec(&metadata)?;
        let hash = self.store_blob(&metadata_bytes).await?;
        let len = metadata_bytes.len() as u64;

        // Store reference in iroh-docs under `_collection` key
        doc.set_hash(self.author_id, b"_collection".to_vec(), hash, len)
            .await?;

        doc.close().await?;

        tracing::info!("Created collection '{}' with id {}", name, namespace_id);

        Ok((namespace_id, metadata))
    }

    /// List every locally registered collection and its metadata when present.
    ///
    /// A registered collection whose `_collection` entry or metadata blob has
    /// not synced yet is listed with `None`.
    pub async fn list_collections(&self) -> Result<Vec<(NamespaceId, Option<CollectionMetadata>)>> {
        use futures::StreamExt;

        let mut collections = Vec::new();
        let mut stream = self.docs.api().list().await?;

        while let Some(result) = stream.next().await {
            let (namespace_id, _capability) = result?;
            let metadata = self.get_collection_metadata(namespace_id).await?;
            collections.push((namespace_id, metadata));
        }

        Ok(collections)
    }

    /// Get collection metadata for a specific namespace
    pub async fn get_collection_metadata(
        &self,
        namespace_id: NamespaceId,
    ) -> Result<Option<CollectionMetadata>> {
        let doc = match self.docs.api().open(namespace_id).await? {
            Some(doc) => doc,
            None => return Ok(None),
        };

        // Query for the _collection entry
        let query = Query::key_exact(b"_collection");
        let entry = doc.get_one(query).await?;

        let metadata = match entry {
            Some(entry) => match self.get_blob(&entry.content_hash()).await? {
                Some(data) => Some(serde_json::from_slice(&data)?),
                None => None,
            },
            None => None,
        };

        doc.close().await?;
        Ok(metadata)
    }

    /// Open a collection, treating an unknown namespace as absent.
    ///
    /// This iroh version signals an unknown namespace inconsistently —
    /// sometimes `Ok(None)`, sometimes an error whose typed
    /// `OpenError::NotFound` does not survive the in-process RPC boundary and
    /// arrives as an opaque error carrying only the display string.
    async fn open_collection(
        &self,
        namespace_id: NamespaceId,
    ) -> Result<Option<iroh_docs::api::Doc>> {
        match self.docs.api().open(namespace_id).await {
            Ok(doc) => Ok(doc),
            Err(e) if e.to_string() == "Replica not found" => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Read the latest entry per key under `prefix`, grouped by document id.
    async fn read_entries(
        &self,
        doc: &iroh_docs::api::Doc,
        prefix: &str,
    ) -> Result<std::collections::BTreeMap<String, DocumentEntries>> {
        let query = Query::single_latest_per_key().key_prefix(prefix);
        let stream = doc.get_many(query).await?;
        tokio::pin!(stream);

        let mut documents = std::collections::BTreeMap::new();
        while let Some(result) = stream.next().await {
            let entry = result?;
            let key = String::from_utf8_lossy(entry.key()).into_owned();
            let Some((doc_id, part)) = key
                .strip_prefix(FILES_PREFIX)
                .and_then(|rest| rest.split_once('/'))
            else {
                continue;
            };

            let entries = documents
                .entry(doc_id.to_string())
                .or_insert_with(DocumentEntries::default);
            match part {
                "meta" => entries.meta = Some(entry),
                "state" => entries.state = Some(entry),
                "source" => entries.source = Some(entry),
                "mime" => entries.mime = Some(entry),
                part if part.starts_with("extractions/") => {
                    entries.extractions.insert(key, entry);
                }
                _ => {}
            }
        }

        Ok(documents)
    }

    /// Read a collection's latest document entries in one scan.
    async fn collection_snapshot(
        &self,
        namespace_id: NamespaceId,
    ) -> Result<Option<std::collections::BTreeMap<String, DocumentEntries>>> {
        let Some(doc) = self.open_collection(namespace_id).await? else {
            return Ok(None);
        };
        let documents = self.read_entries(&doc, FILES_PREFIX).await?;
        doc.close().await?;
        Ok(Some(documents))
    }

    /// Read one document's latest entries in one scan.
    async fn document_entries(
        &self,
        namespace_id: NamespaceId,
        doc_id: &str,
    ) -> Result<Option<DocumentEntries>> {
        let Some(doc) = self.open_collection(namespace_id).await? else {
            return Ok(None);
        };
        let prefix = format!("{}{}/", FILES_PREFIX, doc_id);
        let mut documents = self.read_entries(&doc, &prefix).await?;
        doc.close().await?;
        Ok(Some(documents.remove(doc_id).unwrap_or_default()))
    }

    /// Read a document's latest metadata, if its blob is available.
    async fn read_metadata(
        &self,
        doc_id: &str,
        entry: Option<&Entry>,
    ) -> Result<Option<DocumentMetadata>> {
        let Some(entry) = entry else {
            return Ok(None);
        };
        let Some(data) = self.get_blob(&entry.content_hash()).await? else {
            return Ok(None);
        };
        match serde_json::from_slice(&data) {
            Ok(metadata) => Ok(Some(metadata)),
            Err(e) => {
                tracing::warn!("Failed to parse document metadata for {}: {}", doc_id, e);
                Ok(None)
            }
        }
    }

    /// Read a document's latest lifecycle state, if its blob is available.
    async fn read_state(
        &self,
        doc_id: &str,
        entry: Option<&Entry>,
    ) -> Result<Option<DocumentState>> {
        let Some(entry) = entry else {
            return Ok(None);
        };
        let Some(data) = self.get_blob(&entry.content_hash()).await? else {
            return Ok(None);
        };
        let state: DocumentState = serde_json::from_slice(&data)
            .with_context(|| format!("Invalid lifecycle state for document {doc_id}"))?;

        if let DocumentState::Deleted { deleted_by, .. } = &state {
            let author = entry.author();
            if *deleted_by != author {
                anyhow::bail!(
                    "Document {doc_id} deletion state names author {deleted_by}, but the state entry was written by {author}"
                );
            }
        }

        Ok(Some(state))
    }

    /// Read an extraction entry's content, if its blob is available.
    async fn read_extraction(
        &self,
        blob_id: &str,
        entry: Option<&Entry>,
    ) -> Result<Option<Extraction>> {
        let Some(entry) = entry else {
            return Ok(None);
        };
        let Some(bytes) = self.get_blob(&entry.content_hash()).await? else {
            return Ok(None);
        };
        serde_json::from_slice(&bytes)
            .with_context(|| format!("Invalid extraction for blob {blob_id}"))
            .map(Some)
    }

    /// Read a resource's MIME entry, if its content is available.
    async fn read_mime(&self, blob_id: &str, entry: Option<&Entry>) -> Result<Option<String>> {
        let Some(entry) = entry else {
            return Ok(None);
        };
        let Some(bytes) = self.get_blob(&entry.content_hash()).await? else {
            return Ok(None);
        };
        let mime = String::from_utf8(bytes)
            .with_context(|| format!("Invalid resource MIME type for blob {blob_id}"))?;
        Ok(Some(mime))
    }

    /// The latest extraction among the parser slots in `entries`.
    ///
    /// The newest entry is read directly; when its content has not synced yet,
    /// no older parser slot is substituted.
    async fn latest_extraction_from_entries(
        &self,
        blob_id: &str,
        entries: &DocumentEntries,
    ) -> Result<Option<LatestExtraction>> {
        let Some(entry) = entries.latest_extraction() else {
            return Ok(None);
        };
        let Some(extraction) = self.read_extraction(blob_id, Some(entry)).await? else {
            return Ok(None);
        };
        Ok(Some(LatestExtraction {
            hash: entry.content_hash(),
            extraction,
        }))
    }

    /// Metadata of an active document: readable latest metadata plus a
    /// readable latest `Active` state.
    async fn active_metadata(
        &self,
        doc_id: &str,
        entries: Option<&DocumentEntries>,
    ) -> Result<Option<DocumentMetadata>> {
        let Some(entries) = entries else {
            return Ok(None);
        };
        let state = self.read_state(doc_id, entries.state.as_ref()).await?;
        let Some(metadata) = self.read_metadata(doc_id, entries.meta.as_ref()).await? else {
            return Ok(None);
        };
        Ok(matches!(state, Some(DocumentState::Active)).then_some(metadata))
    }

    /// Read one document's entries and active metadata together.
    async fn active_document(
        &self,
        namespace_id: NamespaceId,
        doc_id: &str,
    ) -> Result<Option<(DocumentMetadata, DocumentEntries)>> {
        let Some(entries) = self.document_entries(namespace_id, doc_id).await? else {
            return Ok(None);
        };
        let metadata = self.active_metadata(doc_id, Some(&entries)).await?;
        Ok(metadata.map(|metadata| (metadata, entries)))
    }

    /// Count documents in a collection.
    ///
    /// Counts active documents only: each needs readable latest metadata and
    /// a readable latest `Active` state.
    pub async fn count_documents(&self, namespace_id: NamespaceId) -> Result<usize> {
        let Some(documents) = self.collection_snapshot(namespace_id).await? else {
            return Ok(0);
        };

        let mut count = 0;
        for (doc_id, entries) in &documents {
            if self.active_metadata(doc_id, Some(entries)).await?.is_some() {
                count += 1;
            }
        }
        Ok(count)
    }

    /// Add a document's immutable source to a collection.
    ///
    /// Stores three entries:
    /// - `files/{id}/meta` - document metadata (JSON)
    /// - `files/{id}/source` - original file bytes
    /// - `files/{id}/state` - lifecycle state, written last as the visibility
    ///   marker
    ///
    /// The document's id is the BLAKE3 hash iroh computes for the source, so
    /// a source already present in the collection is the same document and
    /// adding it again throws, including while that document is deleted.
    pub async fn add_document(
        &self,
        namespace_id: NamespaceId,
        name: &str,
        file_type: &str,
        source_content: &[u8],
    ) -> Result<DocumentMetadata> {
        let source_hash = self.store_blob(source_content).await?;
        let metadata = DocumentMetadata {
            id: source_hash.to_hex(),
            name: name.to_string(),
            file_type: file_type.to_string(),
            tags: Vec::new(),
            created_at: chrono::Utc::now().to_rfc3339(),
        };

        let doc = self
            .docs
            .api()
            .open(namespace_id)
            .await?
            .context("Collection not found")?;

        let meta_key = doc_meta_key(&metadata.id);
        if doc
            .get_one(Query::single_latest_per_key().key_exact(meta_key.as_bytes()))
            .await?
            .is_some()
        {
            anyhow::bail!("Duplicate document: {name}");
        }

        self.store_meta_inner(&doc, &metadata.id, &metadata).await?;

        doc.set_hash(
            self.author_id,
            doc_source_key(&metadata.id).into_bytes(),
            source_hash,
            source_content.len() as u64,
        )
        .await?;

        self.store_state_inner(&doc, &metadata.id, &DocumentState::Active)
            .await?;

        doc.close().await?;

        tracing::info!(
            "Added document '{}' to collection {}",
            metadata.name,
            namespace_id
        );

        Ok(metadata)
    }

    /// List all active documents in a collection.
    ///
    /// Deleted documents and documents whose lifecycle state is missing or not
    /// locally readable are omitted.
    pub async fn list_documents(&self, namespace_id: NamespaceId) -> Result<Vec<DocumentMetadata>> {
        let Some(documents) = self.collection_snapshot(namespace_id).await? else {
            return Ok(Vec::new());
        };

        let mut active = Vec::new();
        for (doc_id, entries) in &documents {
            if let Some(metadata) = self.active_metadata(doc_id, Some(entries)).await? {
                active.push(metadata);
            }
        }
        Ok(active)
    }

    /// List all deleted documents in a collection.
    ///
    /// Each item carries the retained metadata plus the full author id and
    /// RFC 3339 timestamp of the deletion. Documents whose latest metadata or
    /// state blob is not locally readable are omitted.
    pub async fn list_deleted_documents(
        &self,
        namespace_id: NamespaceId,
    ) -> Result<Vec<DeletedDocument>> {
        let Some(documents) = self.collection_snapshot(namespace_id).await? else {
            return Ok(Vec::new());
        };

        let mut deleted = Vec::new();
        for (doc_id, entries) in &documents {
            let Some(DocumentState::Deleted {
                deleted_by,
                deleted_at,
            }) = self.read_state(doc_id, entries.state.as_ref()).await?
            else {
                continue;
            };
            let Some(metadata) = self.read_metadata(doc_id, entries.meta.as_ref()).await? else {
                continue;
            };
            deleted.push(DeletedDocument {
                metadata,
                deleted_by,
                deleted_at,
            });
        }
        Ok(deleted)
    }

    /// List all active documents in a collection with their latest extraction's
    /// page counts.
    ///
    /// The collection is scanned once: each active document's latest extraction
    /// record across parser slots is read from that scan.
    pub async fn list_documents_with_page_counts(
        &self,
        namespace_id: NamespaceId,
    ) -> Result<Vec<(DocumentMetadata, Option<usize>)>> {
        let Some(documents) = self.collection_snapshot(namespace_id).await? else {
            return Ok(Vec::new());
        };

        let mut listed = Vec::new();
        for (doc_id, entries) in &documents {
            let Some(metadata) = self.active_metadata(doc_id, Some(entries)).await? else {
                continue;
            };
            let page_count = self
                .latest_extraction_from_entries(doc_id, entries)
                .await?
                .and_then(|latest| latest.extraction.page_count());
            listed.push((metadata, page_count));
        }
        Ok(listed)
    }

    /// Get a single active document's metadata from a collection by ID.
    pub async fn get_document(
        &self,
        namespace_id: NamespaceId,
        document_id: &str,
    ) -> Result<Option<DocumentMetadata>> {
        Ok(self
            .active_document(namespace_id, document_id)
            .await?
            .map(|(metadata, _)| metadata))
    }

    /// Write an extraction in a blob's parser slot.
    ///
    /// The slot is replaced; a later `latest_extraction` reads this revision.
    pub async fn write_extraction(
        &self,
        namespace_id: NamespaceId,
        blob_id: &str,
        extraction: &Extraction,
    ) -> Result<()> {
        let doc = self
            .docs
            .api()
            .open(namespace_id)
            .await?
            .context("Collection not found")?;

        let extraction_bytes = serde_json::to_vec(extraction)?;
        let extraction_hash = self.store_blob(&extraction_bytes).await?;

        let key = doc_extraction_key(blob_id, &extraction.parser);
        doc.set_hash(
            self.author_id,
            key.into_bytes(),
            extraction_hash,
            extraction_bytes.len() as u64,
        )
        .await?;

        doc.close().await?;
        Ok(())
    }

    /// Read the latest extraction of a blob, whether or not it is a top-level
    /// document.
    ///
    /// The latest parser slot is selected by write timestamp, then key. Its
    /// content must be locally available; this does not fall back to an older
    /// parser slot whose content has synced.
    pub async fn latest_extraction(
        &self,
        namespace_id: NamespaceId,
        blob_id: &str,
    ) -> Result<Option<LatestExtraction>> {
        let Some(entries) = self.document_entries(namespace_id, blob_id).await? else {
            return Ok(None);
        };
        self.latest_extraction_from_entries(blob_id, &entries).await
    }

    /// Read the latest extraction of an active document.
    ///
    /// Returns `Ok(None)` when the document is not active or the latest
    /// extraction's content is not locally available.
    pub async fn document_extraction(
        &self,
        namespace_id: NamespaceId,
        doc_id: &str,
    ) -> Result<Option<LatestExtraction>> {
        let Some((_, entries)) = self.active_document(namespace_id, doc_id).await? else {
            return Ok(None);
        };
        self.latest_extraction_from_entries(doc_id, &entries).await
    }

    /// Latest extraction hashes for active documents, without reading their text.
    pub async fn document_extraction_heads(
        &self,
        namespace_id: NamespaceId,
    ) -> Result<HashMap<String, String>> {
        let Some(documents) = self.collection_snapshot(namespace_id).await? else {
            return Ok(HashMap::new());
        };
        let mut heads = HashMap::new();
        for (id, entries) in &documents {
            if let Some(entry) = entries.latest_extraction() {
                if self.active_metadata(id, Some(entries)).await?.is_some() {
                    heads.insert(id.clone(), entry.content_hash().to_hex());
                }
            }
        }
        Ok(heads)
    }

    /// Read every parser's latest extraction for a blob.
    ///
    /// Slots whose latest content has not synced are omitted.
    pub async fn list_extractions(
        &self,
        namespace_id: NamespaceId,
        blob_id: &str,
    ) -> Result<Vec<LatestExtraction>> {
        let Some(entries) = self.document_entries(namespace_id, blob_id).await? else {
            return Ok(Vec::new());
        };
        let mut extractions = Vec::new();
        for entry in entries.extractions.values() {
            let Some(extraction) = self.read_extraction(blob_id, Some(entry)).await? else {
                continue;
            };
            extractions.push(LatestExtraction {
                hash: entry.content_hash(),
                extraction,
            });
        }
        Ok(extractions)
    }

    /// Read one parser slot's extraction for a blob.
    ///
    /// Returns `Ok(None)` when the slot is absent or its content is not
    /// available locally yet (sync in flight).
    pub async fn get_extraction(
        &self,
        namespace_id: NamespaceId,
        blob_id: &str,
        parser: &ParserId,
    ) -> Result<Option<Extraction>> {
        let Some(entries) = self.document_entries(namespace_id, blob_id).await? else {
            return Ok(None);
        };
        let key = doc_extraction_key(blob_id, parser);
        self.read_extraction(blob_id, entries.extractions.get(&key))
            .await
    }

    /// Number of pages in a document's latest extraction.
    pub async fn page_count(
        &self,
        namespace_id: NamespaceId,
        doc_id: &str,
    ) -> Result<Option<usize>> {
        Ok(self
            .document_extraction(namespace_id, doc_id)
            .await?
            .and_then(|latest| latest.extraction.page_count()))
    }

    /// Register linked bytes as a resource of a collection and return their
    /// hash.
    ///
    /// The resource has no metadata or lifecycle entry, so it is not a
    /// top-level document. Its source entry makes the bytes sync; its MIME
    /// entry lets callers decide whether to load them. Registering the same
    /// bytes again is idempotent.
    pub async fn store_resource(
        &self,
        namespace_id: NamespaceId,
        bytes: &[u8],
        mime: &str,
    ) -> Result<Hash> {
        let hash = self.store_blob(bytes).await?;
        let blob_id = hash.to_hex();

        let doc = self
            .docs
            .api()
            .open(namespace_id)
            .await?
            .context("Collection not found")?;

        let source_key = doc_source_key(&blob_id);
        let source = doc
            .get_one(Query::single_latest_per_key().key_exact(source_key.as_bytes()))
            .await?;
        if let Some(source) = source {
            anyhow::ensure!(
                source.content_hash() == hash,
                "Wrong source hash for resource {blob_id}"
            );
        } else {
            doc.set_hash(
                self.author_id,
                source_key.into_bytes(),
                hash,
                bytes.len() as u64,
            )
            .await?;
        }

        let mime_key = resource_mime_key(&blob_id);
        let mime_hash = Hash::new(mime.as_bytes());
        let existing = doc
            .get_one(Query::single_latest_per_key().key_exact(mime_key.as_bytes()))
            .await?;
        match existing {
            Some(entry) if entry.content_hash() == mime_hash => {
                self.store_blob(mime.as_bytes()).await?;
            }
            Some(_) => anyhow::bail!("Conflicting MIME type for resource {blob_id}"),
            None => {
                doc.set_bytes(
                    self.author_id,
                    mime_key.into_bytes(),
                    mime.as_bytes().to_vec(),
                )
                .await?;
            }
        }

        doc.close().await?;
        Ok(hash)
    }

    /// Read a registered resource's MIME type without loading its bytes.
    pub async fn resource_mime(
        &self,
        namespace_id: NamespaceId,
        hash: Hash,
    ) -> Result<Option<String>> {
        let blob_id = hash.to_hex();
        let Some(entries) = self.document_entries(namespace_id, &blob_id).await? else {
            return Ok(None);
        };
        self.read_mime(&blob_id, entries.mime.as_ref()).await
    }

    /// Read a registered resource's MIME type and bytes.
    ///
    /// Returns `Ok(None)` when the resource is not registered in the collection
    /// or either entry's content is not available locally.
    pub async fn get_resource(
        &self,
        namespace_id: NamespaceId,
        hash: Hash,
    ) -> Result<Option<(String, Vec<u8>)>> {
        let blob_id = hash.to_hex();
        let Some(entries) = self.document_entries(namespace_id, &blob_id).await? else {
            return Ok(None);
        };
        let Some(mime) = self.read_mime(&blob_id, entries.mime.as_ref()).await? else {
            return Ok(None);
        };
        let Some(source) = entries.source.as_ref() else {
            return Ok(None);
        };
        let Some(bytes) = self.get_blob(&source.content_hash()).await? else {
            return Ok(None);
        };
        Ok(Some((mime, bytes)))
    }

    /// Get a document's original source file.
    ///
    /// Returns `Ok(None)` when the document is not active or its source is not
    /// available locally.
    pub async fn get_document_source(
        &self,
        namespace_id: NamespaceId,
        document_id: &str,
    ) -> Result<Option<Vec<u8>>> {
        let Some((_, entries)) = self.active_document(namespace_id, document_id).await? else {
            return Ok(None);
        };
        let Some(entry) = entries.source.as_ref() else {
            return Ok(None);
        };
        self.get_blob(&entry.content_hash()).await
    }

    /// Return the author of a document's source entry.
    ///
    /// Returns `Ok(None)` when the document is not active or its source entry
    /// is absent.
    pub async fn source_author(
        &self,
        namespace_id: NamespaceId,
        document_id: &str,
    ) -> Result<Option<AuthorId>> {
        let Some((_, entries)) = self.active_document(namespace_id, document_id).await? else {
            return Ok(None);
        };
        Ok(entries.source.as_ref().map(|entry| entry.author()))
    }

    /// Reversibly delete a document from a collection.
    ///
    /// Requires an active document. Writes a `Deleted` lifecycle state under
    /// the existing mutation lock; metadata, source and extractions are kept
    /// so the document can be undeleted. Deleting an already deleted document
    /// or an unknown document throws.
    pub async fn delete_document(
        &self,
        namespace_id: NamespaceId,
        document_id: &str,
    ) -> Result<()> {
        let _mutation = self.document_mutations.lock().await;

        let doc = self
            .docs
            .api()
            .open(namespace_id)
            .await?
            .context("Collection not found")?;

        let entries = {
            let prefix = format!("{}{}/", FILES_PREFIX, document_id);
            let mut documents = self.read_entries(&doc, &prefix).await?;
            documents.remove(document_id).unwrap_or_default()
        };
        if self
            .active_metadata(document_id, Some(&entries))
            .await?
            .is_none()
        {
            doc.close().await?;
            anyhow::bail!("Document {document_id} is not active");
        }

        let state = DocumentState::Deleted {
            deleted_by: self.author_id,
            deleted_at: chrono::Utc::now().to_rfc3339(),
        };
        self.store_state_inner(&doc, document_id, &state).await?;
        doc.close().await?;

        tracing::info!(
            "Deleted document '{}' from collection {}",
            document_id,
            namespace_id
        );

        Ok(())
    }

    /// Restore a deleted document.
    ///
    /// Requires a readable `Deleted` lifecycle state and readable metadata.
    /// Writes an `Active` state under the existing mutation lock. Undeleting
    /// an active or unknown document throws.
    pub async fn undelete_document(
        &self,
        namespace_id: NamespaceId,
        document_id: &str,
    ) -> Result<()> {
        let _mutation = self.document_mutations.lock().await;

        let doc = self
            .docs
            .api()
            .open(namespace_id)
            .await?
            .context("Collection not found")?;

        let entries = {
            let prefix = format!("{}{}/", FILES_PREFIX, document_id);
            let mut documents = self.read_entries(&doc, &prefix).await?;
            documents.remove(document_id).unwrap_or_default()
        };
        let state = self.read_state(document_id, entries.state.as_ref()).await?;
        if !matches!(state, Some(DocumentState::Deleted { .. })) {
            doc.close().await?;
            anyhow::bail!("Document {document_id} is not deleted");
        }
        if self
            .read_metadata(document_id, entries.meta.as_ref())
            .await?
            .is_none()
        {
            doc.close().await?;
            anyhow::bail!("Document {document_id} has no readable metadata");
        }

        self.store_state_inner(&doc, document_id, &DocumentState::Active)
            .await?;
        doc.close().await?;

        tracing::info!(
            "Undeleted document '{}' in collection {}",
            document_id,
            namespace_id
        );

        Ok(())
    }

    /// Delete a collection and all its documents
    pub async fn delete_collection(&self, namespace_id: NamespaceId) -> Result<()> {
        self.docs.api().drop_doc(namespace_id).await?;
        self.sharing.clear(namespace_id).await;

        tracing::info!("Deleted collection {}", namespace_id);

        Ok(())
    }

    /// Resume live sync for an existing collection with no initial peers.
    ///
    /// The collection must exist locally. Its stored sync peers are dialed
    /// again by iroh-docs; an imported collection starts accepting incoming
    /// sync requests as well.
    pub async fn resume_sync(&self, namespace_id: NamespaceId) -> Result<()> {
        let doc = self
            .docs
            .api()
            .open(namespace_id)
            .await?
            .context("Collection not found")?;
        doc.start_sync(Vec::new()).await?;
        doc.close().await?;

        tracing::info!("Resumed sync for collection {}", namespace_id);

        Ok(())
    }

    /// Subscribe to document events for a namespace
    ///
    /// Returns the replica handle together with a stream of LiveEvent that includes:
    /// - InsertLocal: When a document is added locally
    /// - InsertRemote: When a document is added from a peer
    /// - ContentReady: When content has been downloaded
    /// - SyncFinished: When a sync operation completes
    ///
    /// The caller owns the handle and closes it once it stops consuming the
    /// stream; opening a replica without closing it leaks a handle.
    pub async fn subscribe(
        &self,
        namespace_id: NamespaceId,
    ) -> Result<(
        iroh_docs::api::Doc,
        impl Stream<Item = Result<LiveEvent>> + Send + Unpin + 'static,
    )> {
        let doc = self
            .docs
            .api()
            .open(namespace_id)
            .await?
            .context("Collection not found")?;

        let stream = doc.subscribe().await?;

        Ok((doc, stream))
    }

    /// Generate a collaboration ticket for a collection.
    ///
    /// The ticket grants write access: whoever imports it can add, change and
    /// delete documents in the collection.
    pub async fn share_collection(&self, namespace_id: NamespaceId) -> Result<String> {
        let doc = self
            .docs
            .api()
            .open(namespace_id)
            .await?
            .context("Collection not found")?;

        // Include relay + direct addresses so peers can connect
        let ticket = doc
            .share(ShareMode::Write, AddrInfoOptions::RelayAndAddresses)
            .await?;

        doc.close().await?;

        tracing::info!("Shared collection {} for collaboration", namespace_id);

        Ok(ticket.to_string())
    }

    /// Returns whether a collection namespace exists locally.
    pub async fn collection_exists(&self, namespace_id: NamespaceId) -> Result<bool> {
        match self.open_collection(namespace_id).await? {
            Some(doc) => {
                doc.close().await?;
                Ok(true)
            }
            None => Ok(false),
        }
    }

    /// Register an imported collection without starting sync.
    ///
    /// The namespace becomes locally known once this returns; its entries and
    /// metadata may still be missing until sync reaches a peer.
    pub async fn register_collection_import(&self, ticket: &DocTicket) -> Result<NamespaceId> {
        tracing::info!(
            "Registering collection {} from ticket with {} peer(s)",
            ticket.capability.id(),
            ticket.nodes.len()
        );

        let doc = self
            .docs
            .api()
            .import_namespace(ticket.capability.clone())
            .await?;
        let namespace_id = doc.id();
        doc.close().await?;

        Ok(namespace_id)
    }

    /// Start syncing a registered collection with the peers from its ticket.
    pub async fn start_collection_sync(&self, ticket: &DocTicket) -> Result<()> {
        let namespace_id = ticket.capability.id();
        let doc = self
            .docs
            .api()
            .open(namespace_id)
            .await?
            .context("Collection not found")?;

        doc.start_sync(ticket.nodes.clone()).await?;
        doc.close().await?;

        tracing::info!("Started sync for collection {}", namespace_id);

        Ok(())
    }

    // =========================================================================
    // Two-phase import methods (for pipeline)
    // =========================================================================

    /// Phase 1: Store a source's bytes into a collection.
    ///
    /// This is the first phase of the pipeline - just copies the source bytes
    /// to iroh storage without text extraction. Creates:
    /// - `files/{id}/meta` - document metadata
    /// - `files/{id}/source` - original source bytes
    ///
    /// `file_type` is the source's MIME type, chosen by the caller from the
    /// parser registry; it is what extraction later dispatches on.
    ///
    /// The document's id is the source's BLAKE3 hash.
    ///
    /// Returns the new document's metadata for the next phase.
    ///
    /// Note: No extraction exists until an extract worker reads the source
    /// with [`Self::extraction_input`] and commits the result with
    /// [`Self::commit_extraction`].
    pub async fn store_source(
        &self,
        path: &std::path::Path,
        namespace_id: NamespaceId,
        file_type: &str,
    ) -> Result<DocumentMetadata> {
        let file_name = path
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .with_context(|| format!("Path {} has no file name", path.display()))?;

        let source_bytes = tokio::fs::read(path)
            .await
            .context("Failed to read source file")?;

        let metadata = self
            .add_document(namespace_id, &file_name, file_type, &source_bytes)
            .await?;

        tracing::info!(
            doc_id = %metadata.id,
            "Stored source for {file_name}"
        );

        Ok(metadata)
    }

    /// Read the MIME type and bytes needed to extract a blob.
    ///
    /// A blob is either an active top-level document or a registered resource.
    /// Returns `Ok(None)` when it is neither, already has an extraction slot,
    /// or its content is not locally ready. A deleted document is not rescued
    /// by its retained source.
    pub async fn extraction_input(
        &self,
        namespace_id: NamespaceId,
        blob_id: &str,
    ) -> Result<Option<(String, Vec<u8>)>> {
        let Some(entries) = self.document_entries(namespace_id, blob_id).await? else {
            return Ok(None);
        };

        if !entries.extractions.is_empty() {
            tracing::debug!(blob_id = %blob_id, "Blob already has an extraction");
            return Ok(None);
        }

        let mime = match self.active_metadata(blob_id, Some(&entries)).await? {
            Some(metadata) => metadata.file_type,
            None => {
                let Some(mime) = self.read_mime(blob_id, entries.mime.as_ref()).await? else {
                    return Ok(None);
                };
                mime
            }
        };
        let source = entries
            .source
            .as_ref()
            .with_context(|| format!("Blob {blob_id} has a MIME type but no source"))?;
        let Some(bytes) = self.get_blob(&source.content_hash()).await? else {
            return Ok(None);
        };
        Ok(Some((mime, bytes)))
    }

    /// Commit an extraction produced from [`Self::extraction_input`].
    ///
    /// Writes `files/{id}/extractions/{parser}`. A deleted document or a
    /// missing resource yields [`CommitOutcome::DocumentGone`] without
    /// recreating any entries.
    pub async fn commit_extraction(
        &self,
        namespace_id: NamespaceId,
        blob_id: &str,
        extraction: &Extraction,
    ) -> Result<CommitOutcome> {
        let _mutation = self.document_mutations.lock().await;

        let Some(entries) = self.document_entries(namespace_id, blob_id).await? else {
            tracing::debug!(blob_id = %blob_id, "Blob gone during extract");
            return Ok(CommitOutcome::DocumentGone);
        };

        let resource = entries.source.is_some() && entries.mime.is_some();
        if !resource
            && self
                .active_metadata(blob_id, Some(&entries))
                .await?
                .is_none()
        {
            tracing::debug!(blob_id = %blob_id, "Blob is neither a document nor a resource");
            return Ok(CommitOutcome::DocumentGone);
        }

        self.write_extraction(namespace_id, blob_id, extraction)
            .await?;

        tracing::info!(
            blob_id = %blob_id,
            "Committed extraction from parser {}",
            extraction.parser.name
        );

        Ok(CommitOutcome::Written)
    }

    /// List `(blob_id, mime)` pairs this node wrote that still need extraction.
    pub async fn pending_extractions(
        &self,
        namespace_id: NamespaceId,
    ) -> Result<Vec<(String, String)>> {
        let Some(documents) = self.collection_snapshot(namespace_id).await? else {
            return Ok(Vec::new());
        };

        let mut pending = Vec::new();
        for (blob_id, entries) in &documents {
            let Some(source) = entries.source.as_ref() else {
                continue;
            };
            if !entries.extractions.is_empty() {
                continue;
            }
            if source.author() == self.author_id {
                if let Some(document) = self.active_metadata(blob_id, Some(entries)).await? {
                    pending.push((blob_id.clone(), document.file_type));
                    continue;
                }
            }
            let local_mime = entries
                .mime
                .as_ref()
                .filter(|entry| entry.author() == self.author_id);
            if let Some(mime) = self.read_mime(blob_id, local_mime).await? {
                pending.push((blob_id.clone(), mime));
            }
        }
        Ok(pending)
    }

    /// Internal helper: serialize + store the metadata entry on an open
    /// doc handle.
    async fn store_meta_inner(
        &self,
        doc: &iroh_docs::api::Doc,
        doc_id: &str,
        metadata: &DocumentMetadata,
    ) -> Result<()> {
        let metadata_bytes = serde_json::to_vec(metadata)?;
        let meta_hash = self.store_blob(&metadata_bytes).await?;
        let meta_key = doc_meta_key(doc_id);
        doc.set_hash(
            self.author_id,
            meta_key.into_bytes(),
            meta_hash,
            metadata_bytes.len() as u64,
        )
        .await?;
        Ok(())
    }

    /// Internal helper: serialize + store a lifecycle state entry on an open
    /// doc handle.
    async fn store_state_inner(
        &self,
        doc: &iroh_docs::api::Doc,
        doc_id: &str,
        state: &DocumentState,
    ) -> Result<()> {
        let state_bytes = serde_json::to_vec(state)?;
        let state_hash = self.store_blob(&state_bytes).await?;
        doc.set_hash(
            self.author_id,
            doc_state_key(doc_id).into_bytes(),
            state_hash,
            state_bytes.len() as u64,
        )
        .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text::{SourceLocation, Unit};
    use std::collections::BTreeSet;

    #[tokio::test]
    async fn test_blob_roundtrip() {
        let temp_dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(temp_dir.path()).await.unwrap();

        let data = b"hello world";
        let hash = storage.store_blob(data).await.unwrap();

        let retrieved = storage.get_blob(&hash).await.unwrap();
        assert_eq!(retrieved, Some(data.to_vec()));
    }

    #[tokio::test]
    async fn test_get_nonexistent_blob() {
        let temp_dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(temp_dir.path()).await.unwrap();

        let fake_hash = Hash::from_bytes([0u8; 32]);
        let result = storage.get_blob(&fake_hash).await.unwrap();
        assert_eq!(result, None);
    }

    #[tokio::test]
    async fn test_malformed_endpoint_key_fails_open() {
        let temp_dir = tempfile::tempdir().unwrap();
        std::fs::write(temp_dir.path().join("endpoint.key"), b"too short").unwrap();

        let Err(err) = Storage::open(temp_dir.path()).await else {
            panic!("malformed endpoint key must fail storage open");
        };
        assert!(
            err.to_string().contains("expected 32"),
            "unexpected error: {err}"
        );
    }

    #[tokio::test]
    async fn test_create_and_list_collections() {
        let temp_dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(temp_dir.path()).await.unwrap();

        // Initially empty
        let collections = storage.list_collections().await.unwrap();
        assert!(collections.is_empty());

        // Create a collection
        let (id, metadata) = storage.create_collection("Test Collection").await.unwrap();
        assert_eq!(metadata.name, "Test Collection");

        // Should now list one collection
        let collections = storage.list_collections().await.unwrap();
        assert_eq!(collections.len(), 1);
        assert_eq!(collections[0].0, id);
        assert_eq!(
            collections[0]
                .1
                .as_ref()
                .map(|metadata| metadata.name.as_str()),
            Some("Test Collection")
        );
    }

    #[tokio::test]
    async fn test_get_collection_metadata() {
        let temp_dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(temp_dir.path()).await.unwrap();

        let (id, _) = storage.create_collection("My Docs").await.unwrap();

        let metadata = storage.get_collection_metadata(id).await.unwrap();
        assert!(metadata.is_some());
        assert_eq!(metadata.unwrap().name, "My Docs");
    }

    #[tokio::test]
    async fn test_count_documents_empty() {
        let temp_dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(temp_dir.path()).await.unwrap();

        let (id, _) = storage.create_collection("Empty").await.unwrap();
        let count = storage.count_documents(id).await.unwrap();
        assert_eq!(count, 0);
    }

    /// Add a document, returning its id: the source's BLAKE3 hash.
    async fn add_document(
        storage: &Storage,
        collection_id: NamespaceId,
        name: &str,
        source: &[u8],
    ) -> String {
        storage
            .add_document(collection_id, name, "application/pdf", source)
            .await
            .unwrap()
            .id
    }

    fn parser(name: &str) -> ParserId {
        ParserId {
            name: name.to_string(),
        }
    }

    fn extraction(parser: ParserId, markdown: &str, page_ends: Vec<usize>) -> Extraction {
        let mut start = 0;
        let units = page_ends
            .into_iter()
            .enumerate()
            .map(|(index, end)| {
                let span = start..end;
                start = end;
                Unit {
                    location: SourceLocation::Page(index + 1),
                    spans: if span.is_empty() {
                        Vec::new()
                    } else {
                        vec![span]
                    },
                }
            })
            .collect();
        Extraction {
            parser,
            markdown: markdown.to_string(),
            units,
            resources: BTreeSet::new(),
        }
    }

    /// Write a metadata entry directly, as a peer editor would.
    async fn write_metadata_entry(
        storage: &Storage,
        collection_id: NamespaceId,
        author: AuthorId,
        metadata: &DocumentMetadata,
    ) {
        let bytes = serde_json::to_vec(metadata).unwrap();
        let hash = storage.store_blob(&bytes).await.unwrap();
        let doc = storage.docs().open(collection_id).await.unwrap().unwrap();
        doc.set_hash(
            author,
            doc_meta_key(&metadata.id).into_bytes(),
            hash,
            bytes.len() as u64,
        )
        .await
        .unwrap();
        doc.close().await.unwrap();
    }

    /// Write a lifecycle state entry directly, as a peer would.
    async fn write_state_entry(
        storage: &Storage,
        collection_id: NamespaceId,
        doc_id: &str,
        author: AuthorId,
        state: &DocumentState,
    ) {
        let bytes = serde_json::to_vec(state).unwrap();
        let hash = storage.store_blob(&bytes).await.unwrap();
        let doc = storage.docs().open(collection_id).await.unwrap().unwrap();
        doc.set_hash(
            author,
            doc_state_key(doc_id).into_bytes(),
            hash,
            bytes.len() as u64,
        )
        .await
        .unwrap();
        doc.close().await.unwrap();
    }

    #[tokio::test]
    async fn test_add_and_list_documents() {
        let temp_dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(temp_dir.path()).await.unwrap();

        let (collection_id, _) = storage.create_collection("My Docs").await.unwrap();

        let source_content = b"PDF bytes here";
        let doc_id = add_document(&storage, collection_id, "test.pdf", source_content).await;

        let extraction = extraction(parser("test-parser"), "0123456789", vec![2, 4, 6, 8, 10]);
        storage
            .write_extraction(collection_id, &doc_id, &extraction)
            .await
            .unwrap();

        // Count should be 1 (counts documents, not entries)
        let count = storage.count_documents(collection_id).await.unwrap();
        assert_eq!(count, 1);

        // List documents (should return 1 document metadata)
        let docs = storage.list_documents(collection_id).await.unwrap();
        assert_eq!(docs.len(), 1);
        assert_eq!(docs[0].id, doc_id);
        assert_eq!(docs[0].name, "test.pdf");
        assert_eq!(
            storage.page_count(collection_id, &doc_id).await.unwrap(),
            Some(5)
        );

        // The latest extraction is the one written to the only parser slot.
        let stored = storage
            .document_extraction(collection_id, &doc_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.extraction, extraction);
        assert_eq!(
            stored.hash,
            Hash::new(serde_json::to_vec(&stored.extraction).unwrap())
        );

        let source = storage
            .get_document_source(collection_id, &doc_id)
            .await
            .unwrap();
        assert_eq!(source, Some(source_content.to_vec()));
    }

    #[tokio::test]
    async fn test_latest_extraction_is_newest_parser_slot() {
        let temp_dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(temp_dir.path()).await.unwrap();
        let (collection_id, _) = storage.create_collection("My Docs").await.unwrap();

        let doc_id = add_document(&storage, collection_id, "test.pdf", b"source").await;

        let first = extraction(parser("first"), "one page", vec![8]);
        let second = extraction(parser("second"), "two pages", vec![3, 9]);
        storage
            .write_extraction(collection_id, &doc_id, &first)
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        storage
            .write_extraction(collection_id, &doc_id, &second)
            .await
            .unwrap();

        // Every parser slot remains individually readable.
        assert_eq!(
            storage
                .get_extraction(collection_id, &doc_id, &first.parser)
                .await
                .unwrap(),
            Some(first.clone())
        );
        assert_eq!(
            storage
                .get_extraction(collection_id, &doc_id, &second.parser)
                .await
                .unwrap(),
            Some(second.clone())
        );

        // The newest slot is the extraction by blob id, independent of any
        // selected parser.
        let latest = storage
            .latest_extraction(collection_id, &doc_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(latest.extraction, second);
        assert_eq!(latest.hash, Hash::new(serde_json::to_vec(&second).unwrap()));
        assert_eq!(
            storage.page_count(collection_id, &doc_id).await.unwrap(),
            Some(2)
        );

        let listed = storage
            .list_extractions(collection_id, &doc_id)
            .await
            .unwrap();
        assert_eq!(listed.len(), 2);
        assert!(listed.iter().any(|item| item.extraction == first));
        assert!(listed.iter().any(|item| item.extraction == second));

        // Replacing the older slot with a newer write makes it latest again.
        let first_again = extraction(parser("first"), "one page again", vec![14]);
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        storage
            .write_extraction(collection_id, &doc_id, &first_again)
            .await
            .unwrap();
        assert_eq!(
            storage
                .latest_extraction(collection_id, &doc_id)
                .await
                .unwrap()
                .unwrap()
                .extraction,
            first_again
        );
        assert_eq!(
            storage.page_count(collection_id, &doc_id).await.unwrap(),
            Some(1)
        );
    }

    #[tokio::test]
    async fn test_shared_extraction_syncs_complete_to_peer() {
        let source_dir = tempfile::tempdir().unwrap();
        let source = Storage::open(source_dir.path()).await.unwrap();
        let (collection_id, _) = source.create_collection("Shared Extraction").await.unwrap();
        let doc_id = add_document(&source, collection_id, "synced.pdf", b"synced source").await;

        let expected = extraction(
            parser("sync-test"),
            "the complete extraction text must arrive",
            vec![9, 20, 29, 40],
        );
        source
            .write_extraction(collection_id, &doc_id, &expected)
            .await
            .unwrap();

        let ticket: DocTicket = source
            .share_collection(collection_id)
            .await
            .unwrap()
            .parse()
            .unwrap();

        let target_dir = tempfile::tempdir().unwrap();
        let target = Storage::open(target_dir.path()).await.unwrap();
        let imported = target.register_collection_import(&ticket).await.unwrap();
        assert_eq!(imported, collection_id);
        target.start_collection_sync(&ticket).await.unwrap();

        let synced = tokio::time::timeout(std::time::Duration::from_secs(30), async {
            loop {
                if let Some(extraction) = target
                    .get_extraction(collection_id, &doc_id, &expected.parser)
                    .await
                    .unwrap()
                {
                    break extraction;
                }
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
        })
        .await
        .expect("shared extraction should become locally readable");

        assert_eq!(synced, expected);
        let latest = target
            .latest_extraction(collection_id, &doc_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(latest.extraction, expected);
        assert_eq!(
            target
                .document_extraction(collection_id, &doc_id)
                .await
                .unwrap()
                .unwrap()
                .extraction,
            latest.extraction
        );
        assert_eq!(
            target.page_count(collection_id, &doc_id).await.unwrap(),
            Some(4)
        );
    }

    #[tokio::test]
    async fn test_list_documents_with_page_counts_matches_single_document_reads() {
        let temp_dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(temp_dir.path()).await.unwrap();
        let (collection_id, _) = storage.create_collection("Page Counts").await.unwrap();

        let no_extraction = add_document(
            &storage,
            collection_id,
            "no-extraction.pdf",
            b"no extraction",
        )
        .await;
        let one_page =
            add_document(&storage, collection_id, "one-page.pdf", b"one page source").await;
        let many_pages = add_document(
            &storage,
            collection_id,
            "many-pages.pdf",
            b"many pages source",
        )
        .await;

        let one = extraction(parser("one"), "012345678", vec![9]);
        storage
            .write_extraction(collection_id, &one_page, &one)
            .await
            .unwrap();

        // The latest parser slot supplies the listed page count.
        let short = extraction(parser("short"), "012345678", vec![9]);
        let long = extraction(parser("long"), "012345678", vec![3, 6, 9]);
        storage
            .write_extraction(collection_id, &many_pages, &short)
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        storage
            .write_extraction(collection_id, &many_pages, &long)
            .await
            .unwrap();

        let listed = storage
            .list_documents_with_page_counts(collection_id)
            .await
            .unwrap();
        assert_eq!(listed.len(), 3);

        let counts: std::collections::HashMap<&str, Option<usize>> = listed
            .iter()
            .map(|(document, count)| (document.id.as_str(), *count))
            .collect();
        assert_eq!(counts[no_extraction.as_str()], None);
        assert_eq!(counts[one_page.as_str()], Some(1));
        assert_eq!(counts[many_pages.as_str()], Some(3));

        // The batch listing reports exactly what the single-document API does.
        for (document, count) in &listed {
            assert_eq!(
                *count,
                storage
                    .page_count(collection_id, &document.id)
                    .await
                    .unwrap(),
                "page count for {}",
                document.name
            );
        }
    }

    #[tokio::test]
    async fn test_delete_document_hides_but_retains_document() {
        let temp_dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(temp_dir.path()).await.unwrap();

        let (collection_id, _) = storage.create_collection("My Docs").await.unwrap();

        let source = b"source1";
        let doc_id = add_document(&storage, collection_id, "first.pdf", source).await;
        add_document(&storage, collection_id, "second.pdf", b"source2").await;

        let worked = extraction(parser("worked"), "doc one", vec![7]);
        storage
            .write_extraction(collection_id, &doc_id, &worked)
            .await
            .unwrap();
        let original_metadata = storage
            .get_document(collection_id, &doc_id)
            .await
            .unwrap()
            .unwrap();

        storage
            .delete_document(collection_id, &doc_id)
            .await
            .unwrap();

        // Deleted documents are absent from every active read surface.
        assert!(storage
            .get_document(collection_id, &doc_id)
            .await
            .unwrap()
            .is_none());
        assert_eq!(
            storage
                .get_document_source(collection_id, &doc_id)
                .await
                .unwrap(),
            None
        );
        assert_eq!(
            storage.source_author(collection_id, &doc_id).await.unwrap(),
            None
        );
        // The retained extraction slot stays readable by blob id, while the
        // active document read surfaces hide it.
        assert_eq!(
            storage
                .get_extraction(collection_id, &doc_id, &worked.parser)
                .await
                .unwrap(),
            Some(worked.clone())
        );
        assert_eq!(
            storage
                .latest_extraction(collection_id, &doc_id)
                .await
                .unwrap()
                .unwrap()
                .extraction,
            worked
        );
        assert_eq!(
            storage
                .document_extraction(collection_id, &doc_id)
                .await
                .unwrap(),
            None
        );
        assert_eq!(
            storage.page_count(collection_id, &doc_id).await.unwrap(),
            None
        );

        // The document disappears from active listings and counts.
        let docs = storage.list_documents(collection_id).await.unwrap();
        assert_eq!(docs.len(), 1);
        assert_eq!(docs[0].name, "second.pdf");
        assert_eq!(storage.count_documents(collection_id).await.unwrap(), 1);
        let listed = storage
            .list_documents_with_page_counts(collection_id)
            .await
            .unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].0.name, "second.pdf");

        // The deleted listing exposes the retained metadata and the deletion
        // author and timestamp.
        let deleted = storage.list_deleted_documents(collection_id).await.unwrap();
        assert_eq!(deleted.len(), 1);
        assert_eq!(deleted[0].metadata.id, doc_id);
        assert_eq!(deleted[0].metadata.name, "first.pdf");
        assert_eq!(deleted[0].deleted_by, storage.author_id());
        assert!(chrono::DateTime::parse_from_rfc3339(&deleted[0].deleted_at).is_ok());

        // Deleting again is invalid.
        assert!(storage
            .delete_document(collection_id, &doc_id)
            .await
            .is_err());

        // Undelete restores the same document with its source, latest
        // extraction and page count intact.
        storage
            .undelete_document(collection_id, &doc_id)
            .await
            .unwrap();
        let restored = storage
            .get_document(collection_id, &doc_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(restored.id, original_metadata.id);
        assert_eq!(restored.name, original_metadata.name);
        assert_eq!(restored.file_type, original_metadata.file_type);
        assert_eq!(restored.tags, original_metadata.tags);
        assert_eq!(restored.created_at, original_metadata.created_at);
        assert_eq!(
            storage
                .get_document_source(collection_id, &doc_id)
                .await
                .unwrap(),
            Some(source.to_vec())
        );
        assert_eq!(
            storage
                .get_extraction(collection_id, &doc_id, &worked.parser)
                .await
                .unwrap(),
            Some(worked.clone())
        );
        assert_eq!(
            storage
                .document_extraction(collection_id, &doc_id)
                .await
                .unwrap()
                .unwrap()
                .extraction,
            worked
        );
        assert_eq!(
            storage.page_count(collection_id, &doc_id).await.unwrap(),
            Some(1)
        );
        assert_eq!(storage.count_documents(collection_id).await.unwrap(), 2);
        assert!(storage
            .list_deleted_documents(collection_id)
            .await
            .unwrap()
            .is_empty());

        // Undeleting an already active document is invalid.
        assert!(storage
            .undelete_document(collection_id, &doc_id)
            .await
            .is_err());
    }

    #[tokio::test]
    async fn test_commit_extraction_after_delete_is_document_gone() {
        let temp_dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(temp_dir.path()).await.unwrap();
        let (collection_id, _) = storage.create_collection("Deleted Doc").await.unwrap();

        let doc_id = add_document(&storage, collection_id, "gone.pdf", b"gone source").await;
        let late = extraction(parser("late"), "extracted after deletion", vec![24]);

        storage
            .delete_document(collection_id, &doc_id)
            .await
            .unwrap();

        // Reading input after deletion is terminal, not an error.
        assert!(storage
            .extraction_input(collection_id, &doc_id)
            .await
            .unwrap()
            .is_none());

        let outcome = storage
            .commit_extraction(collection_id, &doc_id, &late)
            .await
            .unwrap();
        assert!(matches!(outcome, CommitOutcome::DocumentGone));

        // The late commit wrote no extraction; a deleted document keeps its
        // original entries but gains nothing from the racing pipeline.
        assert!(storage
            .get_document(collection_id, &doc_id)
            .await
            .unwrap()
            .is_none());
        assert_eq!(
            storage
                .get_document_source(collection_id, &doc_id)
                .await
                .unwrap(),
            None
        );
        assert_eq!(
            storage
                .get_extraction(collection_id, &doc_id, &late.parser)
                .await
                .unwrap(),
            None
        );
        assert_eq!(
            storage
                .document_extraction(collection_id, &doc_id)
                .await
                .unwrap(),
            None
        );
        assert!(storage
            .list_documents(collection_id)
            .await
            .unwrap()
            .is_empty());
        assert_eq!(storage.count_documents(collection_id).await.unwrap(), 0);

        // Undelete restores the document without the late extraction.
        storage
            .undelete_document(collection_id, &doc_id)
            .await
            .unwrap();
        assert!(storage
            .get_document(collection_id, &doc_id)
            .await
            .unwrap()
            .is_some());
        assert_eq!(
            storage
                .get_extraction(collection_id, &doc_id, &late.parser)
                .await
                .unwrap(),
            None
        );
    }

    #[tokio::test]
    async fn test_document_without_state_is_not_active() {
        let temp_dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(temp_dir.path()).await.unwrap();
        let (collection_id, _) = storage.create_collection("No State").await.unwrap();

        let doc_id = add_document(&storage, collection_id, "state-less.pdf", b"state-less").await;
        let doc = storage.docs().open(collection_id).await.unwrap().unwrap();
        doc.del(storage.author_id(), doc_state_key(&doc_id).into_bytes())
            .await
            .unwrap();
        doc.close().await.unwrap();

        // Metadata and source remain, but without a readable Active state the
        // document is invisible everywhere.
        assert!(storage
            .get_document(collection_id, &doc_id)
            .await
            .unwrap()
            .is_none());
        assert_eq!(
            storage
                .get_document_source(collection_id, &doc_id)
                .await
                .unwrap(),
            None
        );
        assert!(storage
            .list_documents(collection_id)
            .await
            .unwrap()
            .is_empty());
        assert!(storage
            .list_deleted_documents(collection_id)
            .await
            .unwrap()
            .is_empty());
        assert_eq!(storage.count_documents(collection_id).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn test_stale_metadata_write_does_not_change_lifecycle() {
        let temp_dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(temp_dir.path()).await.unwrap();
        let (collection_id, _) = storage.create_collection("Stale Meta").await.unwrap();

        let doc_id = add_document(&storage, collection_id, "original.pdf", b"stale meta").await;
        let original = storage
            .get_document(collection_id, &doc_id)
            .await
            .unwrap()
            .unwrap();
        let peer = storage.docs().author_create().await.unwrap();

        // A peer's newer metadata wins the per-key race without changing
        // lifecycle.
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        let mut renamed = original.clone();
        renamed.name = "renamed.pdf".to_string();
        write_metadata_entry(&storage, collection_id, peer, &renamed).await;
        assert_eq!(
            storage
                .get_document(collection_id, &doc_id)
                .await
                .unwrap()
                .unwrap()
                .name,
            "renamed.pdf"
        );

        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        storage
            .delete_document(collection_id, &doc_id)
            .await
            .unwrap();
        assert!(storage
            .get_document(collection_id, &doc_id)
            .await
            .unwrap()
            .is_none());

        // A metadata edit after deletion also leaves lifecycle untouched.
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        let mut after_delete = renamed.clone();
        after_delete.name = "edited-after-delete.pdf".to_string();
        write_metadata_entry(&storage, collection_id, peer, &after_delete).await;
        assert!(storage
            .get_document(collection_id, &doc_id)
            .await
            .unwrap()
            .is_none());
        assert_eq!(storage.count_documents(collection_id).await.unwrap(), 0);
        let deleted = storage.list_deleted_documents(collection_id).await.unwrap();
        assert_eq!(deleted.len(), 1);
        assert_eq!(deleted[0].metadata.name, "edited-after-delete.pdf");

        storage
            .undelete_document(collection_id, &doc_id)
            .await
            .unwrap();
        assert_eq!(
            storage
                .get_document(collection_id, &doc_id)
                .await
                .unwrap()
                .unwrap()
                .name,
            "edited-after-delete.pdf"
        );
    }

    #[tokio::test]
    async fn test_latest_state_per_key_wins_across_authors() {
        let temp_dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(temp_dir.path()).await.unwrap();
        let (collection_id, _) = storage.create_collection("Multi Author").await.unwrap();

        let doc_id = add_document(&storage, collection_id, "shared.pdf", b"multi author").await;
        let peer = storage.docs().author_create().await.unwrap();

        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        write_state_entry(
            &storage,
            collection_id,
            &doc_id,
            peer,
            &DocumentState::Deleted {
                deleted_by: peer,
                deleted_at: chrono::Utc::now().to_rfc3339(),
            },
        )
        .await;
        assert!(storage
            .get_document(collection_id, &doc_id)
            .await
            .unwrap()
            .is_none());
        let deleted = storage.list_deleted_documents(collection_id).await.unwrap();
        assert_eq!(deleted.len(), 1);
        assert_eq!(deleted[0].deleted_by, peer);

        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        write_state_entry(
            &storage,
            collection_id,
            &doc_id,
            storage.author_id(),
            &DocumentState::Active,
        )
        .await;
        assert!(storage
            .get_document(collection_id, &doc_id)
            .await
            .unwrap()
            .is_some());
        assert!(storage
            .list_deleted_documents(collection_id)
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn test_invalid_lifecycle_state_is_an_error() {
        let temp_dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(temp_dir.path()).await.unwrap();
        let (collection_id, _) = storage.create_collection("Invalid State").await.unwrap();

        let malformed = add_document(&storage, collection_id, "malformed.pdf", b"malformed").await;
        let doc = storage.docs().open(collection_id).await.unwrap().unwrap();
        doc.set_bytes(
            storage.author_id(),
            doc_state_key(&malformed).into_bytes(),
            b"not json".to_vec(),
        )
        .await
        .unwrap();
        doc.close().await.unwrap();
        let err = storage
            .get_document(collection_id, &malformed)
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("Invalid lifecycle state"),
            "unexpected error: {err}"
        );

        let mismatched = add_document(&storage, collection_id, "mismatch.pdf", b"mismatch").await;
        let peer = storage.docs().author_create().await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        write_state_entry(
            &storage,
            collection_id,
            &mismatched,
            peer,
            &DocumentState::Deleted {
                deleted_by: storage.author_id(),
                deleted_at: chrono::Utc::now().to_rfc3339(),
            },
        )
        .await;
        let err = storage
            .get_document(collection_id, &mismatched)
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("deletion state names author"),
            "unexpected error: {err}"
        );
    }

    #[tokio::test]
    async fn test_delete_collection() {
        let temp_dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(temp_dir.path()).await.unwrap();

        // Create two collections
        let (id1, _) = storage.create_collection("First").await.unwrap();
        let (id2, _) = storage.create_collection("Second").await.unwrap();

        assert_eq!(storage.list_collections().await.unwrap().len(), 2);

        // Delete first collection
        storage.delete_collection(id1).await.unwrap();

        // Should have 1 collection left
        let collections = storage.list_collections().await.unwrap();
        assert_eq!(collections.len(), 1);
        assert_eq!(collections[0].0, id2);
    }

    #[tokio::test]
    async fn test_collection_sharing_status_for_created_collection() {
        let temp_dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(temp_dir.path()).await.unwrap();
        let (collection_id, _) = storage.create_collection("Shared").await.unwrap();

        let status = storage
            .collection_sharing_status(collection_id)
            .await
            .unwrap();
        assert!(!status.sync_running);
        assert_eq!(status.connected_peers, 0);
        assert_eq!(status.known_peers, 0);
        assert_eq!(status.last_sync, None);

        let doc = storage.docs().open(collection_id).await.unwrap().unwrap();
        doc.start_sync(Vec::new()).await.unwrap();
        let status = storage
            .collection_sharing_status(collection_id)
            .await
            .unwrap();
        doc.close().await.unwrap();
        assert!(status.sync_running);
    }

    #[tokio::test]
    async fn test_collection_sharing_status_tracks_live_peers_and_syncs() {
        let temp_dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(temp_dir.path()).await.unwrap();
        let (collection_id, _) = storage.create_collection("Tracked").await.unwrap();

        let first = iroh::SecretKey::generate().public();
        let second = iroh::SecretKey::generate().public();
        storage.sharing().peer_connected(collection_id, first).await;
        storage
            .sharing()
            .peer_connected(collection_id, second)
            .await;
        // A repeated NeighborUp for the same peer is still one connection.
        storage.sharing().peer_connected(collection_id, first).await;
        assert_eq!(
            storage
                .collection_sharing_status(collection_id)
                .await
                .unwrap()
                .connected_peers,
            2
        );

        storage
            .sharing()
            .peer_disconnected(collection_id, first)
            .await;
        assert_eq!(
            storage
                .collection_sharing_status(collection_id)
                .await
                .unwrap()
                .connected_peers,
            1
        );

        let summary = LastSyncSummary {
            peer: "peer-1".to_string(),
            finished_at: chrono::Utc::now(),
            entries_received: 3,
            entries_sent: 2,
            error: None,
        };
        storage
            .sharing()
            .sync_finished(collection_id, summary.clone())
            .await;
        assert_eq!(
            storage
                .collection_sharing_status(collection_id)
                .await
                .unwrap()
                .last_sync,
            Some(summary)
        );
    }

    #[tokio::test]
    async fn test_resume_sync_starts_for_existing_collection() {
        let temp_dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(temp_dir.path()).await.unwrap();
        let (collection_id, _) = storage.create_collection("Resumed").await.unwrap();

        assert!(
            !storage
                .collection_sharing_status(collection_id)
                .await
                .unwrap()
                .sync_running
        );
        storage.resume_sync(collection_id).await.unwrap();
        assert!(
            storage
                .collection_sharing_status(collection_id)
                .await
                .unwrap()
                .sync_running
        );
    }

    #[tokio::test]
    async fn test_resume_sync_rejects_unknown_collection() {
        let temp_dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(temp_dir.path()).await.unwrap();

        assert!(storage.resume_sync(NamespaceId::default()).await.is_err());
    }

    #[tokio::test]
    async fn test_delete_collection_clears_live_sharing_state() {
        let source_dir = tempfile::tempdir().unwrap();
        let source = Storage::open(source_dir.path()).await.unwrap();
        let (collection_id, _) = source.create_collection("Reimported").await.unwrap();
        let ticket: DocTicket = source
            .share_collection(collection_id)
            .await
            .unwrap()
            .parse()
            .unwrap();

        let target_dir = tempfile::tempdir().unwrap();
        let target = Storage::open(target_dir.path()).await.unwrap();
        target
            .docs()
            .import_namespace(ticket.capability.clone())
            .await
            .unwrap();

        let peer = iroh::SecretKey::generate().public();
        target.sharing().peer_connected(collection_id, peer).await;
        target
            .sharing()
            .sync_finished(
                collection_id,
                LastSyncSummary {
                    peer: "peer".to_string(),
                    finished_at: chrono::Utc::now(),
                    entries_received: 1,
                    entries_sent: 2,
                    error: None,
                },
            )
            .await;

        let status = target
            .collection_sharing_status(collection_id)
            .await
            .unwrap();
        assert_eq!(status.connected_peers, 1);
        assert!(status.last_sync.is_some());

        target.delete_collection(collection_id).await.unwrap();
        target
            .docs()
            .import_namespace(ticket.capability)
            .await
            .unwrap();

        let status = target
            .collection_sharing_status(collection_id)
            .await
            .unwrap();
        assert_eq!(status.connected_peers, 0);
        assert_eq!(status.last_sync, None);
    }

    #[tokio::test]
    async fn test_collection_sharing_status_unknown_collection() {
        let temp_dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(temp_dir.path()).await.unwrap();

        assert!(storage
            .collection_sharing_status(NamespaceId::default())
            .await
            .is_err());
    }

    #[tokio::test]
    async fn test_duplicate_detection() {
        let temp_dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(temp_dir.path()).await.unwrap();

        let (collection_id, _) = storage.create_collection("Duplicates Test").await.unwrap();

        let source_content = b"unique source content";
        let doc_id = add_document(&storage, collection_id, "report.pdf", source_content).await;

        // The id is the hash iroh computed for the source, so the same source
        // imported again is the same document.
        assert_eq!(doc_id, Hash::new(source_content).to_hex());
        assert!(storage
            .add_document(collection_id, "copy.pdf", "application/pdf", source_content)
            .await
            .is_err());
        assert_eq!(storage.count_documents(collection_id).await.unwrap(), 1);

        // A different source is a different document.
        add_document(&storage, collection_id, "other.pdf", b"different content").await;
        assert_eq!(storage.count_documents(collection_id).await.unwrap(), 2);

        // Deleting hides the source from active reads but keeps it: the same
        // source cannot be imported again while the document is deleted.
        storage
            .delete_document(collection_id, &doc_id)
            .await
            .unwrap();
        assert_eq!(storage.count_documents(collection_id).await.unwrap(), 1);
        assert!(storage
            .add_document(
                collection_id,
                "report.pdf",
                "application/pdf",
                source_content
            )
            .await
            .is_err());
        assert_eq!(storage.count_documents(collection_id).await.unwrap(), 1);
        assert_eq!(
            storage.list_deleted_documents(collection_id).await.unwrap()[0]
                .metadata
                .id,
            doc_id
        );
    }

    #[tokio::test]
    async fn test_two_phase_import() {
        /// One-page PDF with a standard Helvetica text run.
        const TEXT_PDF: &[u8] = include_bytes!("../../tests/fixtures/text.pdf");

        let temp_dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(temp_dir.path()).await.unwrap();
        let (collection_id, _) = storage.create_collection("Two Phase Test").await.unwrap();

        // Create a test PDF file with extractable digital text.
        let pdf_path = temp_dir.path().join("test.pdf");
        let pdf_bytes = TEXT_PDF.to_vec();
        std::fs::write(&pdf_path, &pdf_bytes).unwrap();

        // Phase 1: Store source
        let document = storage
            .store_source(&pdf_path, collection_id, "application/pdf")
            .await
            .unwrap();
        let doc_id = document.id;
        assert_eq!(doc_id, Hash::new(&pdf_bytes).to_hex());

        // After phase 1: metadata exists but no extraction has been written.
        assert!(storage
            .get_document(collection_id, &doc_id)
            .await
            .unwrap()
            .is_some());
        assert_eq!(
            storage.page_count(collection_id, &doc_id).await.unwrap(),
            None
        );
        assert_eq!(
            storage
                .document_extraction(collection_id, &doc_id)
                .await
                .unwrap(),
            None
        );

        // Source should exist
        let source = storage
            .get_document_source(collection_id, &doc_id)
            .await
            .unwrap();
        assert!(source.is_some());
        assert_eq!(source.unwrap(), pdf_bytes);

        // Phase 2: Read the input, extract, register its resources, and commit.
        let (mime, source) = storage
            .extraction_input(collection_id, &doc_id)
            .await
            .unwrap()
            .expect("document should need extraction");
        assert_eq!(mime, "application/pdf");
        let registry = crate::parsers::default_registry();
        let (document_parser, format) = registry.parser_for(&mime).unwrap();
        let parsed = document_parser.extract(format, &source).unwrap();
        for resource in &parsed.resources {
            storage
                .store_resource(collection_id, &resource.bytes, resource.mime)
                .await
                .unwrap();
        }
        let outcome = storage
            .commit_extraction(collection_id, &doc_id, &parsed.extraction)
            .await
            .unwrap();
        assert!(matches!(outcome, CommitOutcome::Written));

        // The latest extraction carries the page structure and text.
        assert_eq!(
            storage.page_count(collection_id, &doc_id).await.unwrap(),
            Some(1)
        );
        let latest = storage
            .document_extraction(collection_id, &doc_id)
            .await
            .unwrap()
            .expect("latest extraction should exist");
        assert_eq!(latest.extraction.page_count(), Some(1));
        assert!(!latest.extraction.project_text().text().is_empty());

        // The same PDF is the same document, so it cannot be imported twice.
        assert!(storage
            .store_source(&pdf_path, collection_id, "application/pdf")
            .await
            .is_err());
        assert_eq!(storage.count_documents(collection_id).await.unwrap(), 1);
    }

    #[tokio::test]
    async fn test_latest_extraction_does_not_fall_back_when_newest_content_is_missing() {
        let temp_dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(temp_dir.path()).await.unwrap();
        let (collection_id, _) = storage.create_collection("Missing Content").await.unwrap();
        let doc_id = add_document(&storage, collection_id, "doc.pdf", b"source").await;

        let available = extraction(parser("available"), "text", vec![4]);
        storage
            .write_extraction(collection_id, &doc_id, &available)
            .await
            .unwrap();

        // A newer parser slot names content this peer has not synced.
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        let missing = parser("missing");
        let doc = storage.docs().open(collection_id).await.unwrap().unwrap();
        doc.set_hash(
            storage.author_id(),
            doc_extraction_key(&doc_id, &missing).into_bytes(),
            Hash::from_bytes([7u8; 32]),
            1,
        )
        .await
        .unwrap();
        doc.close().await.unwrap();

        assert_eq!(
            storage
                .latest_extraction(collection_id, &doc_id)
                .await
                .unwrap(),
            None
        );
        assert_eq!(
            storage
                .document_extraction(collection_id, &doc_id)
                .await
                .unwrap(),
            None
        );
        assert_eq!(
            storage.page_count(collection_id, &doc_id).await.unwrap(),
            None
        );

        let listed = storage
            .list_extractions(collection_id, &doc_id)
            .await
            .unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].extraction, available);
    }

    #[tokio::test]
    async fn test_resource_is_link_only_and_idempotent() {
        let temp_dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(temp_dir.path()).await.unwrap();
        let (collection_id, _) = storage.create_collection("Resources").await.unwrap();

        let bytes = b"image bytes";
        let hash = storage
            .store_resource(collection_id, bytes, "image/png")
            .await
            .unwrap();
        assert_eq!(hash, Hash::new(bytes));
        assert_eq!(
            storage
                .store_resource(collection_id, bytes, "image/png")
                .await
                .unwrap(),
            hash
        );

        assert_eq!(
            storage.resource_mime(collection_id, hash).await.unwrap(),
            Some("image/png".to_string())
        );
        assert_eq!(
            storage.get_resource(collection_id, hash).await.unwrap(),
            Some(("image/png".to_string(), bytes.to_vec()))
        );

        // A resource has no top-level document entry, so it is not listed or
        // counted as a document.
        assert!(storage
            .list_documents(collection_id)
            .await
            .unwrap()
            .is_empty());
        assert_eq!(storage.count_documents(collection_id).await.unwrap(), 0);
        assert_eq!(
            storage
                .latest_extraction(collection_id, &hash.to_hex())
                .await
                .unwrap(),
            None
        );

        let (mime, input) = storage
            .extraction_input(collection_id, &hash.to_hex())
            .await
            .unwrap()
            .expect("resource should need extraction");
        assert_eq!(mime, "image/png");
        assert_eq!(input, bytes);

        let mut child = extraction(parser("image"), "", vec![0]);
        child.resources.insert(hash);
        assert!(matches!(
            storage
                .commit_extraction(collection_id, &hash.to_hex(), &child)
                .await
                .unwrap(),
            CommitOutcome::Written
        ));

        assert_eq!(
            storage
                .latest_extraction(collection_id, &hash.to_hex())
                .await
                .unwrap()
                .unwrap()
                .extraction,
            child
        );
        assert_eq!(
            storage
                .document_extraction(collection_id, &hash.to_hex())
                .await
                .unwrap(),
            None
        );
        assert_eq!(
            storage
                .extraction_input(collection_id, &hash.to_hex())
                .await
                .unwrap(),
            None
        );
        assert!(storage
            .list_documents(collection_id)
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn test_pending_extractions_include_local_documents_and_resources() {
        let temp_dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(temp_dir.path()).await.unwrap();
        let (collection_id, _) = storage.create_collection("Pending").await.unwrap();

        let pending_doc = add_document(&storage, collection_id, "pending.pdf", b"pending").await;
        let extracted_doc = add_document(&storage, collection_id, "done.pdf", b"done").await;
        let extracted = extraction(parser("done"), "done", vec![4]);
        storage
            .write_extraction(collection_id, &extracted_doc, &extracted)
            .await
            .unwrap();

        let resource_hash = storage
            .store_resource(collection_id, b"child", "image/png")
            .await
            .unwrap();
        let extracted_resource = storage
            .store_resource(collection_id, b"child done", "image/png")
            .await
            .unwrap();
        storage
            .write_extraction(
                collection_id,
                &extracted_resource.to_hex(),
                &extraction(parser("done"), "", vec![0]),
            )
            .await
            .unwrap();

        // A source written by a peer is not this node's pending work.
        let peer_doc = add_document(&storage, collection_id, "peer.pdf", b"peer source").await;
        let peer = storage.docs().author_create().await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        let doc = storage.docs().open(collection_id).await.unwrap().unwrap();
        doc.set_hash(
            peer,
            doc_source_key(&peer_doc).into_bytes(),
            Hash::new(b"peer source"),
            b"peer source".len() as u64,
        )
        .await
        .unwrap();
        doc.close().await.unwrap();

        let mut pending = storage.pending_extractions(collection_id).await.unwrap();
        pending.sort();
        let mut expected = vec![
            (pending_doc.clone(), "application/pdf".to_string()),
            (resource_hash.to_hex(), "image/png".to_string()),
        ];
        expected.sort();
        assert_eq!(pending, expected);

        // Committing extraction removes a blob from the pending set.
        storage
            .write_extraction(
                collection_id,
                &pending_doc,
                &extraction(parser("done"), "", vec![0]),
            )
            .await
            .unwrap();
        storage
            .write_extraction(
                collection_id,
                &resource_hash.to_hex(),
                &extraction(parser("done"), "", vec![0]),
            )
            .await
            .unwrap();
        assert!(storage
            .pending_extractions(collection_id)
            .await
            .unwrap()
            .is_empty());
    }
}
