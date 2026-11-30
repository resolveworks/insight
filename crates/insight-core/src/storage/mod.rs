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

use crate::extraction::{Extraction, ParserId};

pub use sharing::{
    CollectionSharingStatus, LastSyncSummary, SharingNetwork, SharingStatusError, SharingTracker,
};

// =============================================================================
// Key Structure Constants
// =============================================================================
//
// Entries follow the pattern: files/{source_id}/{part}
// where part is one of: source, mime, link, meta, state, extractions/{parser}.
// A source's id is the BLAKE3 hash iroh computed for its bytes.
//
// Every source has `source` and `mime` entries. A source linked from another
// extraction has a durable `link` marker. Direct collection membership is the
// separate `meta` + `state` pair, so deleting a root never removes its links,
// bytes or extractions.

/// Key for collection metadata
pub const COLLECTION_KEY: &[u8] = b"_collection";

/// Prefix for all source entries
const FILES_PREFIX: &str = "files/";

/// Suffix for a root's metadata entry
const META_SUFFIX: &str = "/meta";

/// Suffix for a root's lifecycle state entry
const STATE_SUFFIX: &str = "/state";

/// Suffix for a source's bytes entry
const SOURCE_SUFFIX: &str = "/source";

/// Suffix for a source's MIME type entry
const MIME_SUFFIX: &str = "/mime";

/// Suffix for a source's durable linked-registration marker
const LINK_SUFFIX: &str = "/link";

/// Segment for a source's extraction entries
const EXTRACTIONS_SEGMENT: &str = "/extractions/";

/// Build the key for a root's metadata entry.
#[inline]
pub fn root_meta_key(root_id: &str) -> String {
    format!("{}{}{}", FILES_PREFIX, root_id, META_SUFFIX)
}

/// Build the key for a root's lifecycle state entry.
#[inline]
pub fn root_state_key(root_id: &str) -> String {
    format!("{}{}{}", FILES_PREFIX, root_id, STATE_SUFFIX)
}

/// Build the key for a source's bytes entry.
#[inline]
pub fn source_bytes_key(source_id: &str) -> String {
    format!("{}{}{}", FILES_PREFIX, source_id, SOURCE_SUFFIX)
}

/// Build the key for a source's MIME type entry.
#[inline]
pub fn source_mime_key(source_id: &str) -> String {
    format!("{}{}{}", FILES_PREFIX, source_id, MIME_SUFFIX)
}

/// Build the key for a source's linked-registration marker.
#[inline]
pub fn source_link_key(source_id: &str) -> String {
    format!("{}{}{}", FILES_PREFIX, source_id, LINK_SUFFIX)
}

/// Build the key for one of a source's extraction entries.
#[inline]
pub fn source_extraction_key(source_id: &str, parser: &ParserId) -> String {
    format!(
        "{}{}{}{}",
        FILES_PREFIX, source_id, EXTRACTIONS_SEGMENT, parser.name
    )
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

/// Direct collection membership persisted under `files/{id}/meta`.
///
/// The root's id comes from the key and its MIME type from the source's
/// `files/{id}/mime` entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RootMetadata {
    pub name: String,
    pub tags: Vec<String>,
    pub created_at: String,
}

/// A source added directly to a collection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Root {
    pub id: String,
    pub name: String,
    pub mime: String,
    pub tags: Vec<String>,
    pub created_at: String,
}

/// Lifecycle state stored in iroh-docs under `files/{id}/state`.
///
/// Lifecycle is separate from metadata so a stale metadata write cannot
/// change whether a root is visible. A root with no state entry is not active.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum RootState {
    /// The root is visible to listings, extraction and chat.
    Active,
    /// The root is retained but hidden until it is restored.
    Deleted {
        /// Author that performed the deletion.
        deleted_by: AuthorId,
        /// RFC 3339 deletion timestamp.
        deleted_at: String,
    },
}

/// A deleted root as exposed by [`Storage::list_deleted_roots`].
#[derive(Debug, Clone)]
pub struct DeletedRoot {
    /// Root retained from before the deletion.
    pub root: Root,
    /// Author that performed the deletion.
    pub deleted_by: AuthorId,
    /// RFC 3339 deletion timestamp.
    pub deleted_at: String,
}

/// A readable source resolved through collection membership.
///
/// Resolving a source reads only its MIME type. Bytes and the latest
/// extraction are separate reads so opening the original never loads an
/// extraction and reading text never downloads the original media.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    pub id: String,
    pub mime: String,
}

/// Latest entries for one source, collected from a single snapshot scan.
#[derive(Debug, Default)]
struct SourceEntries {
    meta: Option<Entry>,
    state: Option<Entry>,
    source: Option<Entry>,
    mime: Option<Entry>,
    link: Option<Entry>,
    extractions: BTreeMap<String, Entry>,
}

impl SourceEntries {
    fn latest_extraction(&self) -> Option<&Entry> {
        self.extractions
            .values()
            .max_by(|a, b| (a.timestamp(), a.key()).cmp(&(b.timestamp(), b.key())))
    }
}

/// The latest extraction of a source and the content hash it was read from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LatestExtraction {
    /// The extraction record's content hash.
    pub hash: iroh_blobs::Hash,
    /// The extraction record.
    pub extraction: Extraction,
}

/// Outcome of committing a source's extraction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommitOutcome {
    /// The extraction was written.
    Written,
    /// No readable source exists for the id.
    SourceGone,
}

/// Storage layer using iroh for P2P content-addressed storage
///
/// Uses iroh_docs::Engine via the Docs protocol wrapper for native event subscriptions.
/// This enables subscribing to LiveEvent (InsertLocal, InsertRemote) for reactive indexing.
pub struct Storage {
    /// Content-addressed blob storage (source bytes, extractions, metadata)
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
    /// Serializes source mutations that must observe one consistent state:
    /// root membership, link registration, extraction commits and deletion.
    source_mutations: tokio::sync::Mutex<()>,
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
            source_mutations: tokio::sync::Mutex::new(()),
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

    /// Store bytes in blob storage and return the hash.
    ///
    /// Creates a permanent tag to prevent garbage collection. Source bytes are
    /// read through [`Self::source`] and [`Self::source_bytes`], never by an
    /// arbitrary hash outside storage.
    pub(crate) async fn store_blob(&self, data: &[u8]) -> Result<Hash> {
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

    /// Get bytes from blob storage by hash for storage-internal reads.
    pub(crate) async fn get_blob(&self, hash: &Hash) -> Result<Option<Vec<u8>>> {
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

    /// Read the latest entry per key under `prefix`, grouped by source id.
    async fn read_entries(
        &self,
        doc: &iroh_docs::api::Doc,
        prefix: &str,
    ) -> Result<std::collections::BTreeMap<String, SourceEntries>> {
        let query = Query::single_latest_per_key().key_prefix(prefix);
        let stream = doc.get_many(query).await?;
        tokio::pin!(stream);

        let mut sources = std::collections::BTreeMap::new();
        while let Some(result) = stream.next().await {
            let entry = result?;
            let key = String::from_utf8_lossy(entry.key()).into_owned();
            let Some((source_id, part)) = key
                .strip_prefix(FILES_PREFIX)
                .and_then(|rest| rest.split_once('/'))
            else {
                continue;
            };

            let entries = sources
                .entry(source_id.to_string())
                .or_insert_with(SourceEntries::default);
            match part {
                "meta" => entries.meta = Some(entry),
                "state" => entries.state = Some(entry),
                "source" => entries.source = Some(entry),
                "mime" => entries.mime = Some(entry),
                "link" => entries.link = Some(entry),
                part if part.starts_with("extractions/") => {
                    entries.extractions.insert(key, entry);
                }
                _ => {}
            }
        }

        Ok(sources)
    }

    /// Read a collection's latest source entries in one scan.
    async fn collection_snapshot(
        &self,
        namespace_id: NamespaceId,
    ) -> Result<Option<std::collections::BTreeMap<String, SourceEntries>>> {
        let Some(doc) = self.open_collection(namespace_id).await? else {
            return Ok(None);
        };
        let sources = self.read_entries(&doc, FILES_PREFIX).await?;
        doc.close().await?;
        Ok(Some(sources))
    }

    /// Read one source's latest entries in one scan.
    async fn source_entries(
        &self,
        namespace_id: NamespaceId,
        source_id: &str,
    ) -> Result<Option<SourceEntries>> {
        let Some(doc) = self.open_collection(namespace_id).await? else {
            return Ok(None);
        };
        let prefix = format!("{}{}/", FILES_PREFIX, source_id);
        let mut sources = self.read_entries(&doc, &prefix).await?;
        doc.close().await?;
        Ok(Some(sources.remove(source_id).unwrap_or_default()))
    }

    /// Read a root's latest metadata, if its content has synced.
    async fn read_metadata(
        &self,
        root_id: &str,
        entry: Option<&Entry>,
    ) -> Result<Option<RootMetadata>> {
        let Some(entry) = entry else {
            return Ok(None);
        };
        let Some(data) = self.get_blob(&entry.content_hash()).await? else {
            return Ok(None);
        };
        serde_json::from_slice(&data)
            .with_context(|| format!("Invalid metadata for root {root_id}"))
            .map(Some)
    }

    /// Read a root's latest lifecycle state, if its content has synced.
    async fn read_state(&self, root_id: &str, entry: Option<&Entry>) -> Result<Option<RootState>> {
        let Some(entry) = entry else {
            return Ok(None);
        };
        let Some(data) = self.get_blob(&entry.content_hash()).await? else {
            return Ok(None);
        };
        let state: RootState = serde_json::from_slice(&data)
            .with_context(|| format!("Invalid root state for root {root_id}"))?;

        if let RootState::Deleted { deleted_by, .. } = &state {
            let author = entry.author();
            if *deleted_by != author {
                anyhow::bail!(
                    "Root {root_id} deletion state names author {deleted_by}, but the state entry was written by {author}"
                );
            }
        }

        Ok(Some(state))
    }

    /// Read an extraction entry's content, if its blob is available.
    async fn read_extraction(
        &self,
        source_id: &str,
        entry: Option<&Entry>,
    ) -> Result<Option<Extraction>> {
        let Some(entry) = entry else {
            return Ok(None);
        };
        let Some(bytes) = self.get_blob(&entry.content_hash()).await? else {
            return Ok(None);
        };
        serde_json::from_slice(&bytes)
            .with_context(|| format!("Invalid extraction for source {source_id}"))
            .map(Some)
    }

    /// Read a source's MIME entry, if its content is available.
    async fn read_mime(&self, source_id: &str, entry: Option<&Entry>) -> Result<Option<String>> {
        let Some(entry) = entry else {
            return Ok(None);
        };
        let Some(bytes) = self.get_blob(&entry.content_hash()).await? else {
            return Ok(None);
        };
        String::from_utf8(bytes)
            .with_context(|| format!("Invalid source MIME type for source {source_id}"))
            .map(Some)
    }

    /// Read a source's MIME entry, if the registration has synced.
    async fn readable_mime(
        &self,
        source_id: &str,
        entries: &SourceEntries,
    ) -> Result<Option<String>> {
        self.read_mime(source_id, entries.mime.as_ref()).await
    }

    /// Validate that a source entry names the source id's content hash.
    fn source_content_hash(source_id: &str, entry: &Entry) -> Result<Hash> {
        let expected: Hash = source_id
            .parse()
            .with_context(|| format!("Source {source_id} has an invalid id"))?;
        if entry.content_hash() != expected {
            anyhow::bail!(
                "Source {source_id} points at content {}, expected {expected}",
                entry.content_hash()
            );
        }
        Ok(expected)
    }

    /// Resolve a collection-scoped source through linked registration or
    /// direct active membership.
    ///
    /// Missing local content yields `None`; malformed or conflicting entries
    /// throw.
    async fn resolve_source(
        &self,
        source_id: &str,
        entries: &SourceEntries,
    ) -> Result<Option<Source>> {
        let readable = if entries.link.is_some() {
            true
        } else {
            matches!(
                self.read_state(source_id, entries.state.as_ref()).await?,
                Some(RootState::Active)
            )
        };
        if !readable {
            return Ok(None);
        }

        let Some(source) = entries.source.as_ref() else {
            return Ok(None);
        };
        Self::source_content_hash(source_id, source)?;

        let Some(mime) = self.readable_mime(source_id, entries).await? else {
            return Ok(None);
        };
        Ok(Some(Source {
            id: source_id.to_string(),
            mime,
        }))
    }

    /// The latest extraction among the parser slots in `entries`.
    ///
    /// The newest entry is read directly; when its content has not synced yet,
    /// no older parser slot is substituted.
    async fn latest_extraction_from_entries(
        &self,
        source_id: &str,
        entries: &SourceEntries,
    ) -> Result<Option<LatestExtraction>> {
        let Some(entry) = entries.latest_extraction() else {
            return Ok(None);
        };
        let Some(extraction) = self.read_extraction(source_id, Some(entry)).await? else {
            return Ok(None);
        };
        Ok(Some(LatestExtraction {
            hash: entry.content_hash(),
            extraction,
        }))
    }

    /// Metadata of an active root: readable latest metadata plus a readable
    /// latest `Active` state.
    async fn active_root_metadata(
        &self,
        root_id: &str,
        entries: Option<&SourceEntries>,
    ) -> Result<Option<RootMetadata>> {
        let Some(entries) = entries else {
            return Ok(None);
        };
        let state = self.read_state(root_id, entries.state.as_ref()).await?;
        let Some(metadata) = self.read_metadata(root_id, entries.meta.as_ref()).await? else {
            return Ok(None);
        };
        Ok(matches!(state, Some(RootState::Active)).then_some(metadata))
    }

    /// Build a root from metadata and its source's MIME registration.
    async fn root_from_entries(
        &self,
        root_id: &str,
        metadata: RootMetadata,
        entries: &SourceEntries,
    ) -> Result<Option<Root>> {
        let Some(mime) = self.readable_mime(root_id, entries).await? else {
            return Ok(None);
        };
        Ok(Some(Root {
            id: root_id.to_string(),
            name: metadata.name,
            mime,
            tags: metadata.tags,
            created_at: metadata.created_at,
        }))
    }

    /// Read one root's entries, active metadata and MIME together.
    async fn active_root(
        &self,
        namespace_id: NamespaceId,
        root_id: &str,
    ) -> Result<Option<(RootMetadata, SourceEntries)>> {
        let Some(entries) = self.source_entries(namespace_id, root_id).await? else {
            return Ok(None);
        };
        let metadata = self.active_root_metadata(root_id, Some(&entries)).await?;
        Ok(metadata.map(|metadata| (metadata, entries)))
    }

    /// Count roots in a collection.
    ///
    /// Counts active roots only: each needs readable latest metadata and
    /// a readable latest `Active` state.
    pub async fn count_roots(&self, namespace_id: NamespaceId) -> Result<usize> {
        let Some(sources) = self.collection_snapshot(namespace_id).await? else {
            return Ok(0);
        };

        let mut count = 0;
        for (root_id, entries) in &sources {
            if self
                .active_root_metadata(root_id, Some(entries))
                .await?
                .is_some()
            {
                count += 1;
            }
        }
        Ok(count)
    }

    /// Add a source directly to a collection.
    ///
    /// Registers the source's bytes and MIME type once, then writes root
    /// metadata and an `Active` state last as the visibility marker. The root's
    /// id is the BLAKE3 hash iroh computed for the source, so adding the same
    /// bytes again throws, including while the root is deleted.
    pub async fn add_root(
        &self,
        namespace_id: NamespaceId,
        name: &str,
        mime: &str,
        source_content: &[u8],
    ) -> Result<Root> {
        let _mutation = self.source_mutations.lock().await;

        let source_hash = self.store_blob(source_content).await?;
        let root_id = source_hash.to_hex();
        let metadata = RootMetadata {
            name: name.to_string(),
            tags: Vec::new(),
            created_at: chrono::Utc::now().to_rfc3339(),
        };

        let doc = self
            .docs
            .api()
            .open(namespace_id)
            .await?
            .context("Collection not found")?;

        let meta_key = root_meta_key(&root_id);
        if doc
            .get_one(Query::single_latest_per_key().key_exact(meta_key.as_bytes()))
            .await?
            .is_some()
        {
            doc.close().await?;
            anyhow::bail!("Duplicate root: {name}");
        }

        self.store_source_registration_inner(
            &doc,
            &root_id,
            source_hash,
            source_content.len() as u64,
            mime,
        )
        .await?;
        self.store_root_meta_inner(&doc, &root_id, &metadata)
            .await?;
        self.store_root_state_inner(&doc, &root_id, &RootState::Active)
            .await?;

        doc.close().await?;

        tracing::info!(
            "Added root '{}' to collection {}",
            metadata.name,
            namespace_id
        );

        Ok(Root {
            id: root_id,
            name: metadata.name,
            mime: mime.to_string(),
            tags: metadata.tags,
            created_at: metadata.created_at,
        })
    }

    /// Read a whole file and add it as a root.
    ///
    /// `mime` is the source's media type, chosen by the caller from the parser
    /// registry; it is what extraction later dispatches on.
    pub async fn store_root(
        &self,
        path: &std::path::Path,
        namespace_id: NamespaceId,
        mime: &str,
    ) -> Result<Root> {
        let file_name = path
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .with_context(|| format!("Path {} has no file name", path.display()))?;

        let source_bytes = tokio::fs::read(path)
            .await
            .context("Failed to read source file")?;

        let root = self
            .add_root(namespace_id, &file_name, mime, &source_bytes)
            .await?;

        tracing::info!(source_id = %root.id, "Stored source for {file_name}");

        Ok(root)
    }

    /// List all active roots in a collection.
    pub async fn list_roots(&self, namespace_id: NamespaceId) -> Result<Vec<Root>> {
        let Some(sources) = self.collection_snapshot(namespace_id).await? else {
            return Ok(Vec::new());
        };

        let mut roots = Vec::new();
        for (root_id, entries) in &sources {
            let Some(metadata) = self.active_root_metadata(root_id, Some(entries)).await? else {
                continue;
            };
            if let Some(root) = self.root_from_entries(root_id, metadata, entries).await? {
                roots.push(root);
            }
        }
        Ok(roots)
    }

    /// List all deleted roots in a collection.
    pub async fn list_deleted_roots(&self, namespace_id: NamespaceId) -> Result<Vec<DeletedRoot>> {
        let Some(sources) = self.collection_snapshot(namespace_id).await? else {
            return Ok(Vec::new());
        };

        let mut deleted = Vec::new();
        for (root_id, entries) in &sources {
            let Some(RootState::Deleted {
                deleted_by,
                deleted_at,
            }) = self.read_state(root_id, entries.state.as_ref()).await?
            else {
                continue;
            };
            let Some(metadata) = self.read_metadata(root_id, entries.meta.as_ref()).await? else {
                continue;
            };
            let Some(root) = self.root_from_entries(root_id, metadata, entries).await? else {
                continue;
            };
            deleted.push(DeletedRoot {
                root,
                deleted_by,
                deleted_at,
            });
        }
        Ok(deleted)
    }

    /// List all active roots in a collection with their latest extraction's
    /// page counts.
    ///
    /// The collection is scanned once: each active root's latest extraction
    /// record across parser slots is read from that scan.
    pub async fn list_roots_with_page_counts(
        &self,
        namespace_id: NamespaceId,
    ) -> Result<Vec<(Root, Option<usize>)>> {
        let Some(sources) = self.collection_snapshot(namespace_id).await? else {
            return Ok(Vec::new());
        };

        let mut listed = Vec::new();
        for (root_id, entries) in &sources {
            let Some(metadata) = self.active_root_metadata(root_id, Some(entries)).await? else {
                continue;
            };
            let Some(root) = self.root_from_entries(root_id, metadata, entries).await? else {
                continue;
            };
            let page_count = self
                .latest_extraction_from_entries(root_id, entries)
                .await?
                .and_then(|latest| latest.extraction.page_count());
            listed.push((root, page_count));
        }
        Ok(listed)
    }

    /// Get a single active root from a collection by id.
    pub async fn get_root(&self, namespace_id: NamespaceId, root_id: &str) -> Result<Option<Root>> {
        let Some((metadata, entries)) = self.active_root(namespace_id, root_id).await? else {
            return Ok(None);
        };
        self.root_from_entries(root_id, metadata, &entries).await
    }

    /// Resolve a collection-scoped source.
    ///
    /// Returns `Ok(None)` when the source is neither linked nor an active root,
    /// or its MIME type has not synced. Deleted roots remain readable only when
    /// the same source is also registered as a link.
    pub async fn source(
        &self,
        namespace_id: NamespaceId,
        source_id: &str,
    ) -> Result<Option<Source>> {
        let Some(entries) = self.source_entries(namespace_id, source_id).await? else {
            return Ok(None);
        };
        self.resolve_source(source_id, &entries).await
    }

    /// Read a readable source's original bytes.
    ///
    /// The caller supplies a source id, but this read is still collection
    /// scoped: it resolves the same membership as [`Self::source`] first.
    pub async fn source_bytes(
        &self,
        namespace_id: NamespaceId,
        source_id: &str,
    ) -> Result<Option<Vec<u8>>> {
        let Some(entries) = self.source_entries(namespace_id, source_id).await? else {
            return Ok(None);
        };
        if self.resolve_source(source_id, &entries).await?.is_none() {
            return Ok(None);
        }
        let Some(source) = entries.source.as_ref() else {
            return Ok(None);
        };
        self.get_blob(&source.content_hash()).await
    }

    /// Write an extraction in a source's parser slot.
    ///
    /// The slot is replaced; a later `latest_extraction` reads this revision.
    async fn write_extraction(
        &self,
        namespace_id: NamespaceId,
        source_id: &str,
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

        let key = source_extraction_key(source_id, &extraction.parser);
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

    /// Read the latest extraction of a readable source.
    ///
    /// The latest parser slot is selected by write timestamp, then key. Its
    /// content must be locally available; this does not fall back to an older
    /// parser slot whose content has synced.
    pub async fn latest_extraction(
        &self,
        namespace_id: NamespaceId,
        source_id: &str,
    ) -> Result<Option<LatestExtraction>> {
        let Some(entries) = self.source_entries(namespace_id, source_id).await? else {
            return Ok(None);
        };
        if self.resolve_source(source_id, &entries).await?.is_none() {
            return Ok(None);
        }
        self.latest_extraction_from_entries(source_id, &entries)
            .await
    }

    /// Latest extraction hashes for active roots, without reading their text.
    pub async fn root_extraction_heads(
        &self,
        namespace_id: NamespaceId,
    ) -> Result<HashMap<String, String>> {
        let Some(sources) = self.collection_snapshot(namespace_id).await? else {
            return Ok(HashMap::new());
        };
        let mut heads = HashMap::new();
        for (root_id, entries) in &sources {
            if let Some(entry) = entries.latest_extraction() {
                if self
                    .active_root_metadata(root_id, Some(entries))
                    .await?
                    .is_some()
                {
                    heads.insert(root_id.clone(), entry.content_hash().to_hex());
                }
            }
        }
        Ok(heads)
    }

    /// Read every parser's latest extraction for a readable source.
    ///
    /// Slots whose latest content has not synced are omitted.
    pub async fn list_extractions(
        &self,
        namespace_id: NamespaceId,
        source_id: &str,
    ) -> Result<Vec<LatestExtraction>> {
        let Some(entries) = self.source_entries(namespace_id, source_id).await? else {
            return Ok(Vec::new());
        };
        if self.resolve_source(source_id, &entries).await?.is_none() {
            return Ok(Vec::new());
        }
        let mut extractions = Vec::new();
        for entry in entries.extractions.values() {
            let Some(extraction) = self.read_extraction(source_id, Some(entry)).await? else {
                continue;
            };
            extractions.push(LatestExtraction {
                hash: entry.content_hash(),
                extraction,
            });
        }
        Ok(extractions)
    }

    /// Read one parser slot's extraction for a readable source.
    ///
    /// Returns `Ok(None)` when the slot is absent or its content is not
    /// available locally yet (sync in flight).
    pub async fn get_extraction(
        &self,
        namespace_id: NamespaceId,
        source_id: &str,
        parser: &ParserId,
    ) -> Result<Option<Extraction>> {
        let Some(entries) = self.source_entries(namespace_id, source_id).await? else {
            return Ok(None);
        };
        if self.resolve_source(source_id, &entries).await?.is_none() {
            return Ok(None);
        }
        let key = source_extraction_key(source_id, parser);
        self.read_extraction(source_id, entries.extractions.get(&key))
            .await
    }

    /// Number of pages in an active root's latest extraction.
    pub async fn page_count(
        &self,
        namespace_id: NamespaceId,
        root_id: &str,
    ) -> Result<Option<usize>> {
        let Some((_, entries)) = self.active_root(namespace_id, root_id).await? else {
            return Ok(None);
        };
        Ok(self
            .latest_extraction_from_entries(root_id, &entries)
            .await?
            .and_then(|latest| latest.extraction.page_count()))
    }

    /// Register a source linked from an extraction and return its hash.
    ///
    /// Registration is durable: deleting a root never removes it. The source
    /// bytes and MIME type are shared with direct roots, so registering the
    /// same bytes again is idempotent and a different MIME type throws.
    pub async fn register_link(
        &self,
        namespace_id: NamespaceId,
        bytes: &[u8],
        mime: &str,
    ) -> Result<Hash> {
        let _mutation = self.source_mutations.lock().await;

        let hash = self.store_blob(bytes).await?;
        let source_id = hash.to_hex();

        let doc = self
            .docs
            .api()
            .open(namespace_id)
            .await?
            .context("Collection not found")?;

        self.store_source_registration_inner(&doc, &source_id, hash, bytes.len() as u64, mime)
            .await?;

        let link_key = source_link_key(&source_id);
        let existing = doc
            .get_one(Query::single_latest_per_key().key_exact(link_key.as_bytes()))
            .await?;
        if existing.is_none() {
            doc.set_bytes(self.author_id, link_key.into_bytes(), b"linked".to_vec())
                .await?;
        }

        doc.close().await?;
        Ok(hash)
    }

    /// Reversibly delete a root from a collection.
    ///
    /// Requires an active root. Writes a `Deleted` lifecycle state under the
    /// mutation lock; metadata, source, MIME, links and extractions are kept so
    /// the root can be restored and links stay readable. Deleting an already
    /// deleted or unknown root throws.
    pub async fn delete_root(&self, namespace_id: NamespaceId, root_id: &str) -> Result<()> {
        let _mutation = self.source_mutations.lock().await;

        let doc = self
            .docs
            .api()
            .open(namespace_id)
            .await?
            .context("Collection not found")?;

        let entries = {
            let prefix = format!("{}{}/", FILES_PREFIX, root_id);
            let mut sources = self.read_entries(&doc, &prefix).await?;
            sources.remove(root_id).unwrap_or_default()
        };
        if self
            .active_root_metadata(root_id, Some(&entries))
            .await?
            .is_none()
        {
            doc.close().await?;
            anyhow::bail!("Root {root_id} is not active");
        }

        let state = RootState::Deleted {
            deleted_by: self.author_id,
            deleted_at: chrono::Utc::now().to_rfc3339(),
        };
        self.store_root_state_inner(&doc, root_id, &state).await?;
        doc.close().await?;

        tracing::info!(
            "Deleted root '{}' from collection {}",
            root_id,
            namespace_id
        );

        Ok(())
    }

    /// Restore a deleted root.
    ///
    /// Requires a readable `Deleted` lifecycle state and readable metadata.
    /// Writes an `Active` state under the mutation lock. Restoring an active or
    /// unknown root throws.
    pub async fn restore_root(&self, namespace_id: NamespaceId, root_id: &str) -> Result<()> {
        let _mutation = self.source_mutations.lock().await;

        let doc = self
            .docs
            .api()
            .open(namespace_id)
            .await?
            .context("Collection not found")?;

        let entries = {
            let prefix = format!("{}{}/", FILES_PREFIX, root_id);
            let mut sources = self.read_entries(&doc, &prefix).await?;
            sources.remove(root_id).unwrap_or_default()
        };
        let state = self.read_state(root_id, entries.state.as_ref()).await?;
        if !matches!(state, Some(RootState::Deleted { .. })) {
            doc.close().await?;
            anyhow::bail!("Root {root_id} is not deleted");
        }
        if self
            .read_metadata(root_id, entries.meta.as_ref())
            .await?
            .is_none()
        {
            doc.close().await?;
            anyhow::bail!("Root {root_id} has no readable metadata");
        }

        self.store_root_state_inner(&doc, root_id, &RootState::Active)
            .await?;
        doc.close().await?;

        tracing::info!("Restored root '{}' in collection {}", root_id, namespace_id);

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

    /// Read the MIME type and bytes needed to extract a source.
    ///
    /// A source is readable when it has a durable link or is an active root.
    /// Returns `Ok(None)` when it is neither readable, already has an
    /// extraction slot, or its content is not locally ready. A deleted
    /// standalone root is not rescued by its retained source.
    pub async fn extraction_input(
        &self,
        namespace_id: NamespaceId,
        source_id: &str,
    ) -> Result<Option<(String, Vec<u8>)>> {
        let Some(entries) = self.source_entries(namespace_id, source_id).await? else {
            return Ok(None);
        };

        let Some(source) = self.resolve_source(source_id, &entries).await? else {
            return Ok(None);
        };

        if !entries.extractions.is_empty() {
            tracing::debug!(source_id = %source_id, "Source already has an extraction");
            return Ok(None);
        }

        let Some(entry) = entries.source.as_ref() else {
            return Ok(None);
        };
        let Some(bytes) = self.get_blob(&entry.content_hash()).await? else {
            return Ok(None);
        };
        Ok(Some((source.mime, bytes)))
    }

    /// Commit an extraction produced from [`Self::extraction_input`].
    ///
    /// Writes `files/{id}/extractions/{parser}`. An unreadable source (a
    /// deleted standalone root, or one whose link vanished) yields
    /// [`CommitOutcome::SourceGone`] without recreating any entries.
    pub async fn commit_extraction(
        &self,
        namespace_id: NamespaceId,
        source_id: &str,
        extraction: &Extraction,
    ) -> Result<CommitOutcome> {
        let _mutation = self.source_mutations.lock().await;

        let Some(entries) = self.source_entries(namespace_id, source_id).await? else {
            tracing::debug!(source_id = %source_id, "Source gone during extract");
            return Ok(CommitOutcome::SourceGone);
        };

        if self.resolve_source(source_id, &entries).await?.is_none() {
            tracing::debug!(source_id = %source_id, "Source is no longer readable");
            return Ok(CommitOutcome::SourceGone);
        }

        self.write_extraction(namespace_id, source_id, extraction)
            .await?;

        tracing::info!(
            source_id = %source_id,
            "Committed extraction from parser {}",
            extraction.parser.name
        );

        Ok(CommitOutcome::Written)
    }

    /// List `(source_id, mime)` pairs this node registered locally that still
    /// need extraction.
    ///
    /// Local intent is the latest direct membership or link registration
    /// written by this author. A source whose bytes and MIME arrived from a
    /// peer is not extracted merely because this node has them.
    pub async fn pending_extractions(
        &self,
        namespace_id: NamespaceId,
    ) -> Result<Vec<(String, String)>> {
        let Some(sources) = self.collection_snapshot(namespace_id).await? else {
            return Ok(Vec::new());
        };

        let mut pending = Vec::new();
        for (source_id, entries) in &sources {
            if !entries.extractions.is_empty() || !self.registered_locally(entries) {
                continue;
            }
            let Some(source) = self.resolve_source(source_id, entries).await? else {
                continue;
            };
            pending.push((source_id.clone(), source.mime));
        }
        Ok(pending)
    }

    /// Whether this author wrote the source's direct membership or link
    /// registration.
    fn registered_locally(&self, entries: &SourceEntries) -> bool {
        entries
            .meta
            .as_ref()
            .is_some_and(|entry| entry.author() == self.author_id)
            || entries
                .link
                .as_ref()
                .is_some_and(|entry| entry.author() == self.author_id)
    }

    /// Register a source's shared bytes and MIME type on an open doc handle.
    ///
    /// The caller has already stored the source bytes. The source entry's
    /// content hash must remain the id's hash. A source may have only one MIME
    /// registration; a conflicting one throws.
    async fn store_source_registration_inner(
        &self,
        doc: &iroh_docs::api::Doc,
        source_id: &str,
        source_hash: Hash,
        source_len: u64,
        mime: &str,
    ) -> Result<()> {
        let source_key = source_bytes_key(source_id);
        let existing = doc
            .get_one(Query::single_latest_per_key().key_exact(source_key.as_bytes()))
            .await?;
        match existing {
            Some(entry) if entry.content_hash() == source_hash => {}
            Some(entry) => anyhow::bail!(
                "Source {source_id} points at content {}, expected {source_hash}",
                entry.content_hash()
            ),
            None => {
                doc.set_hash(
                    self.author_id,
                    source_key.into_bytes(),
                    source_hash,
                    source_len,
                )
                .await?;
            }
        }

        let mime_key = source_mime_key(source_id);
        let mime_hash = Hash::new(mime.as_bytes());
        let existing = doc
            .get_one(Query::single_latest_per_key().key_exact(mime_key.as_bytes()))
            .await?;
        match existing {
            Some(entry) if entry.content_hash() == mime_hash => {
                self.store_blob(mime.as_bytes()).await?;
            }
            Some(_) => anyhow::bail!("Conflicting MIME type for source {source_id}"),
            None => {
                self.store_blob(mime.as_bytes()).await?;
                doc.set_hash(
                    self.author_id,
                    mime_key.into_bytes(),
                    mime_hash,
                    mime.len() as u64,
                )
                .await?;
            }
        }
        Ok(())
    }

    /// Internal helper: serialize + store root metadata on an open doc handle.
    async fn store_root_meta_inner(
        &self,
        doc: &iroh_docs::api::Doc,
        root_id: &str,
        metadata: &RootMetadata,
    ) -> Result<()> {
        let metadata_bytes = serde_json::to_vec(metadata)?;
        let meta_hash = self.store_blob(&metadata_bytes).await?;
        let meta_key = root_meta_key(root_id);
        doc.set_hash(
            self.author_id,
            meta_key.into_bytes(),
            meta_hash,
            metadata_bytes.len() as u64,
        )
        .await?;
        Ok(())
    }

    /// Internal helper: serialize + store a root lifecycle state on an open
    /// doc handle.
    async fn store_root_state_inner(
        &self,
        doc: &iroh_docs::api::Doc,
        root_id: &str,
        state: &RootState,
    ) -> Result<()> {
        let state_bytes = serde_json::to_vec(state)?;
        let state_hash = self.store_blob(&state_bytes).await?;
        doc.set_hash(
            self.author_id,
            root_state_key(root_id).into_bytes(),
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
    use crate::extraction::{SourceLocation, Unit};
    use std::collections::BTreeSet;

    const PDF_MIME: &str = "application/pdf";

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

        let collections = storage.list_collections().await.unwrap();
        assert!(collections.is_empty());

        let (id, metadata) = storage.create_collection("Test Collection").await.unwrap();
        assert_eq!(metadata.name, "Test Collection");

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
    async fn test_count_roots_empty() {
        let temp_dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(temp_dir.path()).await.unwrap();

        let (id, _) = storage.create_collection("Empty").await.unwrap();
        let count = storage.count_roots(id).await.unwrap();
        assert_eq!(count, 0);
    }

    /// Add a root, returning it.
    async fn add_root(
        storage: &Storage,
        collection_id: NamespaceId,
        name: &str,
        source: &[u8],
    ) -> Root {
        storage
            .add_root(collection_id, name, PDF_MIME, source)
            .await
            .unwrap()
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
            links: BTreeSet::new(),
        }
    }

    /// Write a root metadata entry directly, as a peer editor would.
    async fn write_root_metadata_entry(
        storage: &Storage,
        collection_id: NamespaceId,
        author: AuthorId,
        root_id: &str,
        metadata: &RootMetadata,
    ) {
        let bytes = serde_json::to_vec(metadata).unwrap();
        let hash = storage.store_blob(&bytes).await.unwrap();
        let doc = storage.docs().open(collection_id).await.unwrap().unwrap();
        doc.set_hash(
            author,
            root_meta_key(root_id).into_bytes(),
            hash,
            bytes.len() as u64,
        )
        .await
        .unwrap();
        doc.close().await.unwrap();
    }

    /// Write a root lifecycle state entry directly, as a peer would.
    async fn write_root_state_entry(
        storage: &Storage,
        collection_id: NamespaceId,
        root_id: &str,
        author: AuthorId,
        state: &RootState,
    ) {
        let bytes = serde_json::to_vec(state).unwrap();
        let hash = storage.store_blob(&bytes).await.unwrap();
        let doc = storage.docs().open(collection_id).await.unwrap().unwrap();
        doc.set_hash(
            author,
            root_state_key(root_id).into_bytes(),
            hash,
            bytes.len() as u64,
        )
        .await
        .unwrap();
        doc.close().await.unwrap();
    }

    /// Write a source's bytes and MIME entries directly, as a synced peer
    /// would have left them.
    async fn write_remote_source(
        storage: &Storage,
        collection_id: NamespaceId,
        author: AuthorId,
        bytes: &[u8],
        mime: &str,
    ) -> String {
        let hash = storage.store_blob(bytes).await.unwrap();
        let source_id = hash.to_hex();
        let doc = storage.docs().open(collection_id).await.unwrap().unwrap();
        doc.set_hash(
            author,
            source_bytes_key(&source_id).into_bytes(),
            hash,
            bytes.len() as u64,
        )
        .await
        .unwrap();
        doc.set_hash(
            author,
            source_mime_key(&source_id).into_bytes(),
            Hash::new(mime.as_bytes()),
            mime.len() as u64,
        )
        .await
        .unwrap();
        doc.close().await.unwrap();
        source_id
    }

    #[tokio::test]
    async fn test_add_and_list_roots() {
        let temp_dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(temp_dir.path()).await.unwrap();

        let (collection_id, _) = storage.create_collection("My Docs").await.unwrap();

        let source_content = b"PDF bytes here";
        let root = add_root(&storage, collection_id, "test.pdf", source_content).await;
        assert_eq!(root.id, Hash::new(source_content).to_hex());
        assert_eq!(root.name, "test.pdf");
        assert_eq!(root.mime, PDF_MIME);
        assert!(root.tags.is_empty());
        assert!(chrono::DateTime::parse_from_rfc3339(&root.created_at).is_ok());

        let extraction = extraction(parser("test-parser"), "0123456789", vec![2, 4, 6, 8, 10]);
        storage
            .write_extraction(collection_id, &root.id, &extraction)
            .await
            .unwrap();

        assert_eq!(storage.count_roots(collection_id).await.unwrap(), 1);
        assert_eq!(
            storage.list_roots(collection_id).await.unwrap(),
            vec![root.clone()]
        );
        assert_eq!(
            storage.get_root(collection_id, &root.id).await.unwrap(),
            Some(root.clone())
        );
        assert_eq!(
            storage.page_count(collection_id, &root.id).await.unwrap(),
            Some(5)
        );

        let source = storage
            .source(collection_id, &root.id)
            .await
            .unwrap()
            .expect("active root should resolve as a source");
        assert_eq!(
            source,
            Source {
                id: root.id.clone(),
                mime: PDF_MIME.to_string(),
            }
        );
        assert_eq!(
            storage.source_bytes(collection_id, &root.id).await.unwrap(),
            Some(source_content.to_vec())
        );

        let stored = storage
            .latest_extraction(collection_id, &root.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.extraction, extraction);
        assert_eq!(
            stored.hash,
            Hash::new(serde_json::to_vec(&stored.extraction).unwrap())
        );
        assert_eq!(
            storage
                .root_extraction_heads(collection_id)
                .await
                .unwrap()
                .get(&root.id),
            Some(&stored.hash.to_hex())
        );
    }

    #[tokio::test]
    async fn test_latest_extraction_is_newest_parser_slot() {
        let temp_dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(temp_dir.path()).await.unwrap();
        let (collection_id, _) = storage.create_collection("My Docs").await.unwrap();

        let root = add_root(&storage, collection_id, "test.pdf", b"source").await;

        let first = extraction(parser("first"), "one page", vec![8]);
        let second = extraction(parser("second"), "two pages", vec![3, 9]);
        storage
            .write_extraction(collection_id, &root.id, &first)
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        storage
            .write_extraction(collection_id, &root.id, &second)
            .await
            .unwrap();

        assert_eq!(
            storage
                .get_extraction(collection_id, &root.id, &first.parser)
                .await
                .unwrap(),
            Some(first.clone())
        );
        assert_eq!(
            storage
                .get_extraction(collection_id, &root.id, &second.parser)
                .await
                .unwrap(),
            Some(second.clone())
        );

        let latest = storage
            .latest_extraction(collection_id, &root.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(latest.extraction, second);
        assert_eq!(latest.hash, Hash::new(serde_json::to_vec(&second).unwrap()));
        assert_eq!(
            storage.page_count(collection_id, &root.id).await.unwrap(),
            Some(2)
        );

        let listed = storage
            .list_extractions(collection_id, &root.id)
            .await
            .unwrap();
        assert_eq!(listed.len(), 2);
        assert!(listed.iter().any(|item| item.extraction == first));
        assert!(listed.iter().any(|item| item.extraction == second));

        let first_again = extraction(parser("first"), "one page again", vec![14]);
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        storage
            .write_extraction(collection_id, &root.id, &first_again)
            .await
            .unwrap();
        assert_eq!(
            storage
                .latest_extraction(collection_id, &root.id)
                .await
                .unwrap()
                .unwrap()
                .extraction,
            first_again
        );
        assert_eq!(
            storage.page_count(collection_id, &root.id).await.unwrap(),
            Some(1)
        );
    }

    #[tokio::test]
    async fn test_shared_extraction_syncs_complete_to_peer() {
        let source_dir = tempfile::tempdir().unwrap();
        let source = Storage::open(source_dir.path()).await.unwrap();
        let (collection_id, _) = source.create_collection("Shared Extraction").await.unwrap();
        let root = add_root(&source, collection_id, "synced.pdf", b"synced source").await;

        let expected = extraction(
            parser("sync-test"),
            "the complete extraction text must arrive",
            vec![9, 20, 29, 40],
        );
        source
            .write_extraction(collection_id, &root.id, &expected)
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
                    .get_extraction(collection_id, &root.id, &expected.parser)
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
            .latest_extraction(collection_id, &root.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(latest.extraction, expected);
        assert_eq!(
            target
                .get_root(collection_id, &root.id)
                .await
                .unwrap()
                .unwrap()
                .mime,
            PDF_MIME
        );
        assert_eq!(
            target.page_count(collection_id, &root.id).await.unwrap(),
            Some(4)
        );
    }

    #[tokio::test]
    async fn test_list_roots_with_page_counts_matches_single_root_reads() {
        let temp_dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(temp_dir.path()).await.unwrap();
        let (collection_id, _) = storage.create_collection("Page Counts").await.unwrap();

        let no_extraction = add_root(
            &storage,
            collection_id,
            "no-extraction.pdf",
            b"no extraction",
        )
        .await;
        let one_page = add_root(&storage, collection_id, "one-page.pdf", b"one page source").await;
        let many_pages = add_root(
            &storage,
            collection_id,
            "many-pages.pdf",
            b"many pages source",
        )
        .await;

        let one = extraction(parser("one"), "012345678", vec![9]);
        storage
            .write_extraction(collection_id, &one_page.id, &one)
            .await
            .unwrap();

        let short = extraction(parser("short"), "012345678", vec![9]);
        let long = extraction(parser("long"), "012345678", vec![3, 6, 9]);
        storage
            .write_extraction(collection_id, &many_pages.id, &short)
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        storage
            .write_extraction(collection_id, &many_pages.id, &long)
            .await
            .unwrap();

        let listed = storage
            .list_roots_with_page_counts(collection_id)
            .await
            .unwrap();
        assert_eq!(listed.len(), 3);

        let counts: std::collections::HashMap<&str, Option<usize>> = listed
            .iter()
            .map(|(root, count)| (root.id.as_str(), *count))
            .collect();
        assert_eq!(counts[no_extraction.id.as_str()], None);
        assert_eq!(counts[one_page.id.as_str()], Some(1));
        assert_eq!(counts[many_pages.id.as_str()], Some(3));

        for (root, count) in &listed {
            assert_eq!(
                *count,
                storage.page_count(collection_id, &root.id).await.unwrap(),
                "page count for {}",
                root.name
            );
        }
    }

    #[tokio::test]
    async fn test_delete_root_hides_but_retains_root() {
        let temp_dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(temp_dir.path()).await.unwrap();

        let (collection_id, _) = storage.create_collection("My Docs").await.unwrap();

        let source = b"source1";
        let root = add_root(&storage, collection_id, "first.pdf", source).await;
        add_root(&storage, collection_id, "second.pdf", b"source2").await;

        let worked = extraction(parser("worked"), "doc one", vec![7]);
        storage
            .write_extraction(collection_id, &root.id, &worked)
            .await
            .unwrap();

        storage.delete_root(collection_id, &root.id).await.unwrap();

        // A deleted standalone root is not readable anywhere.
        assert!(storage
            .get_root(collection_id, &root.id)
            .await
            .unwrap()
            .is_none());
        assert!(storage
            .source(collection_id, &root.id)
            .await
            .unwrap()
            .is_none());
        assert_eq!(
            storage.source_bytes(collection_id, &root.id).await.unwrap(),
            None
        );
        assert_eq!(
            storage
                .latest_extraction(collection_id, &root.id)
                .await
                .unwrap(),
            None
        );
        assert_eq!(
            storage
                .get_extraction(collection_id, &root.id, &worked.parser)
                .await
                .unwrap(),
            None
        );
        assert_eq!(
            storage.page_count(collection_id, &root.id).await.unwrap(),
            None
        );

        let roots = storage.list_roots(collection_id).await.unwrap();
        assert_eq!(roots.len(), 1);
        assert_eq!(roots[0].name, "second.pdf");
        assert_eq!(storage.count_roots(collection_id).await.unwrap(), 1);
        let listed = storage
            .list_roots_with_page_counts(collection_id)
            .await
            .unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].0.name, "second.pdf");

        let deleted = storage.list_deleted_roots(collection_id).await.unwrap();
        assert_eq!(deleted.len(), 1);
        assert_eq!(deleted[0].root.id, root.id);
        assert_eq!(deleted[0].root.name, "first.pdf");
        assert_eq!(deleted[0].root.mime, PDF_MIME);
        assert_eq!(deleted[0].deleted_by, storage.author_id());
        assert!(chrono::DateTime::parse_from_rfc3339(&deleted[0].deleted_at).is_ok());

        assert!(storage.delete_root(collection_id, &root.id).await.is_err());

        // Restoring makes the same root, source and extraction readable again.
        storage.restore_root(collection_id, &root.id).await.unwrap();
        assert_eq!(
            storage.get_root(collection_id, &root.id).await.unwrap(),
            Some(root.clone())
        );
        assert_eq!(
            storage.source_bytes(collection_id, &root.id).await.unwrap(),
            Some(source.to_vec())
        );
        assert_eq!(
            storage
                .latest_extraction(collection_id, &root.id)
                .await
                .unwrap()
                .unwrap()
                .extraction,
            worked
        );
        assert_eq!(
            storage.page_count(collection_id, &root.id).await.unwrap(),
            Some(1)
        );
        assert_eq!(storage.count_roots(collection_id).await.unwrap(), 2);
        assert!(storage
            .list_deleted_roots(collection_id)
            .await
            .unwrap()
            .is_empty());

        assert!(storage.restore_root(collection_id, &root.id).await.is_err());
    }

    #[tokio::test]
    async fn test_deleted_linked_source_stays_readable_but_deleted_root_does_not() {
        let temp_dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(temp_dir.path()).await.unwrap();
        let (collection_id, _) = storage.create_collection("Links").await.unwrap();

        let linked_bytes = b"linked image bytes";
        let linked_hash = storage
            .register_link(collection_id, linked_bytes, "image/png")
            .await
            .unwrap();
        let linked_id = linked_hash.to_hex();
        let linked_extraction = extraction(parser("image"), "an image", vec![0]);
        storage
            .write_extraction(collection_id, &linked_id, &linked_extraction)
            .await
            .unwrap();

        // The same bytes can be added directly without changing the link.
        let linked_root = storage
            .add_root(collection_id, "image.png", "image/png", linked_bytes)
            .await
            .unwrap();
        assert_eq!(linked_root.id, linked_id);
        assert_eq!(
            storage.list_roots(collection_id).await.unwrap(),
            vec![linked_root]
        );

        storage
            .delete_root(collection_id, &linked_id)
            .await
            .unwrap();

        // The link keeps the source readable after its root listing is deleted.
        assert_eq!(
            storage.source(collection_id, &linked_id).await.unwrap(),
            Some(Source {
                id: linked_id.clone(),
                mime: "image/png".to_string(),
            })
        );
        assert_eq!(
            storage
                .source_bytes(collection_id, &linked_id)
                .await
                .unwrap(),
            Some(linked_bytes.to_vec())
        );
        assert_eq!(
            storage
                .latest_extraction(collection_id, &linked_id)
                .await
                .unwrap()
                .unwrap()
                .extraction,
            linked_extraction
        );
        assert!(storage.list_roots(collection_id).await.unwrap().is_empty());
        assert_eq!(
            storage
                .list_deleted_roots(collection_id)
                .await
                .unwrap()
                .len(),
            1
        );

        // A deleted root without a link is not readable, even with the same
        // retained bytes and extraction.
        let standalone = add_root(&storage, collection_id, "standalone.pdf", b"standalone").await;
        let standalone_extraction = extraction(parser("standalone"), "standalone text", vec![15]);
        storage
            .write_extraction(collection_id, &standalone.id, &standalone_extraction)
            .await
            .unwrap();
        storage
            .delete_root(collection_id, &standalone.id)
            .await
            .unwrap();

        assert!(storage
            .source(collection_id, &standalone.id)
            .await
            .unwrap()
            .is_none());
        assert_eq!(
            storage
                .source_bytes(collection_id, &standalone.id)
                .await
                .unwrap(),
            None
        );
        assert_eq!(
            storage
                .latest_extraction(collection_id, &standalone.id)
                .await
                .unwrap(),
            None
        );

        // Registering a link makes the deleted standalone root readable again
        // without restoring its listing.
        storage
            .register_link(collection_id, b"standalone", PDF_MIME)
            .await
            .unwrap();
        assert!(storage
            .source(collection_id, &standalone.id)
            .await
            .unwrap()
            .is_some());
        assert!(storage.list_roots(collection_id).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn test_commit_extraction_after_delete_is_source_gone() {
        let temp_dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(temp_dir.path()).await.unwrap();
        let (collection_id, _) = storage.create_collection("Deleted Root").await.unwrap();

        let root = add_root(&storage, collection_id, "gone.pdf", b"gone source").await;
        let late = extraction(parser("late"), "extracted after deletion", vec![24]);

        storage.delete_root(collection_id, &root.id).await.unwrap();

        assert!(storage
            .extraction_input(collection_id, &root.id)
            .await
            .unwrap()
            .is_none());

        let outcome = storage
            .commit_extraction(collection_id, &root.id, &late)
            .await
            .unwrap();
        assert!(matches!(outcome, CommitOutcome::SourceGone));

        assert!(storage
            .get_root(collection_id, &root.id)
            .await
            .unwrap()
            .is_none());
        assert_eq!(
            storage
                .get_extraction(collection_id, &root.id, &late.parser)
                .await
                .unwrap(),
            None
        );
        assert!(storage.list_roots(collection_id).await.unwrap().is_empty());
        assert_eq!(storage.count_roots(collection_id).await.unwrap(), 0);

        storage.restore_root(collection_id, &root.id).await.unwrap();
        assert!(storage
            .get_root(collection_id, &root.id)
            .await
            .unwrap()
            .is_some());
        assert_eq!(
            storage
                .get_extraction(collection_id, &root.id, &late.parser)
                .await
                .unwrap(),
            None
        );
    }

    #[tokio::test]
    async fn test_root_without_state_is_not_active() {
        let temp_dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(temp_dir.path()).await.unwrap();
        let (collection_id, _) = storage.create_collection("No State").await.unwrap();

        let root = add_root(&storage, collection_id, "state-less.pdf", b"state-less").await;
        let doc = storage.docs().open(collection_id).await.unwrap().unwrap();
        doc.del(storage.author_id(), root_state_key(&root.id).into_bytes())
            .await
            .unwrap();
        doc.close().await.unwrap();

        assert!(storage
            .get_root(collection_id, &root.id)
            .await
            .unwrap()
            .is_none());
        assert!(storage
            .source(collection_id, &root.id)
            .await
            .unwrap()
            .is_none());
        assert!(storage.list_roots(collection_id).await.unwrap().is_empty());
        assert!(storage
            .list_deleted_roots(collection_id)
            .await
            .unwrap()
            .is_empty());
        assert_eq!(storage.count_roots(collection_id).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn test_stale_metadata_write_does_not_change_lifecycle() {
        let temp_dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(temp_dir.path()).await.unwrap();
        let (collection_id, _) = storage.create_collection("Stale Meta").await.unwrap();

        let root = add_root(&storage, collection_id, "original.pdf", b"stale meta").await;
        let peer = storage.docs().author_create().await.unwrap();

        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        let mut renamed = RootMetadata {
            name: "renamed.pdf".to_string(),
            tags: root.tags.clone(),
            created_at: root.created_at.clone(),
        };
        write_root_metadata_entry(&storage, collection_id, peer, &root.id, &renamed).await;
        assert_eq!(
            storage
                .get_root(collection_id, &root.id)
                .await
                .unwrap()
                .unwrap()
                .name,
            "renamed.pdf"
        );

        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        storage.delete_root(collection_id, &root.id).await.unwrap();
        assert!(storage
            .get_root(collection_id, &root.id)
            .await
            .unwrap()
            .is_none());

        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        renamed.name = "edited-after-delete.pdf".to_string();
        write_root_metadata_entry(&storage, collection_id, peer, &root.id, &renamed).await;
        assert!(storage
            .get_root(collection_id, &root.id)
            .await
            .unwrap()
            .is_none());
        assert_eq!(storage.count_roots(collection_id).await.unwrap(), 0);
        let deleted = storage.list_deleted_roots(collection_id).await.unwrap();
        assert_eq!(deleted.len(), 1);
        assert_eq!(deleted[0].root.name, "edited-after-delete.pdf");

        storage.restore_root(collection_id, &root.id).await.unwrap();
        assert_eq!(
            storage
                .get_root(collection_id, &root.id)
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

        let root = add_root(&storage, collection_id, "shared.pdf", b"multi author").await;
        let peer = storage.docs().author_create().await.unwrap();

        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        write_root_state_entry(
            &storage,
            collection_id,
            &root.id,
            peer,
            &RootState::Deleted {
                deleted_by: peer,
                deleted_at: chrono::Utc::now().to_rfc3339(),
            },
        )
        .await;
        assert!(storage
            .get_root(collection_id, &root.id)
            .await
            .unwrap()
            .is_none());
        let deleted = storage.list_deleted_roots(collection_id).await.unwrap();
        assert_eq!(deleted.len(), 1);
        assert_eq!(deleted[0].deleted_by, peer);

        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        write_root_state_entry(
            &storage,
            collection_id,
            &root.id,
            storage.author_id(),
            &RootState::Active,
        )
        .await;
        assert!(storage
            .get_root(collection_id, &root.id)
            .await
            .unwrap()
            .is_some());
        assert!(storage
            .list_deleted_roots(collection_id)
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn test_invalid_root_state_is_an_error() {
        let temp_dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(temp_dir.path()).await.unwrap();
        let (collection_id, _) = storage.create_collection("Invalid State").await.unwrap();

        let malformed = add_root(&storage, collection_id, "malformed.pdf", b"malformed").await;
        let doc = storage.docs().open(collection_id).await.unwrap().unwrap();
        doc.set_bytes(
            storage.author_id(),
            root_state_key(&malformed.id).into_bytes(),
            b"not json".to_vec(),
        )
        .await
        .unwrap();
        doc.close().await.unwrap();
        let err = storage
            .get_root(collection_id, &malformed.id)
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("Invalid root state"),
            "unexpected error: {err}"
        );

        let mismatched = add_root(&storage, collection_id, "mismatch.pdf", b"mismatch").await;
        let peer = storage.docs().author_create().await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        write_root_state_entry(
            &storage,
            collection_id,
            &mismatched.id,
            peer,
            &RootState::Deleted {
                deleted_by: storage.author_id(),
                deleted_at: chrono::Utc::now().to_rfc3339(),
            },
        )
        .await;
        let err = storage
            .get_root(collection_id, &mismatched.id)
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("deletion state names author"),
            "unexpected error: {err}"
        );
    }

    #[tokio::test]
    async fn test_malformed_root_metadata_is_an_error() {
        let temp_dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(temp_dir.path()).await.unwrap();
        let (collection_id, _) = storage.create_collection("Invalid Meta").await.unwrap();

        let root = add_root(&storage, collection_id, "malformed.pdf", b"malformed meta").await;
        let doc = storage.docs().open(collection_id).await.unwrap().unwrap();
        doc.set_bytes(
            storage.author_id(),
            root_meta_key(&root.id).into_bytes(),
            b"not json".to_vec(),
        )
        .await
        .unwrap();
        doc.close().await.unwrap();

        let err = storage.get_root(collection_id, &root.id).await.unwrap_err();
        assert!(
            err.to_string().contains("Invalid metadata"),
            "unexpected error: {err}"
        );
    }

    #[tokio::test]
    async fn test_delete_collection() {
        let temp_dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(temp_dir.path()).await.unwrap();

        let (id1, _) = storage.create_collection("First").await.unwrap();
        let (id2, _) = storage.create_collection("Second").await.unwrap();

        assert_eq!(storage.list_collections().await.unwrap().len(), 2);

        storage.delete_collection(id1).await.unwrap();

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
        let root = add_root(&storage, collection_id, "report.pdf", source_content).await;
        assert_eq!(root.id, Hash::new(source_content).to_hex());
        assert!(storage
            .add_root(collection_id, "copy.pdf", PDF_MIME, source_content)
            .await
            .is_err());
        assert_eq!(storage.count_roots(collection_id).await.unwrap(), 1);

        add_root(&storage, collection_id, "other.pdf", b"different content").await;
        assert_eq!(storage.count_roots(collection_id).await.unwrap(), 2);

        storage.delete_root(collection_id, &root.id).await.unwrap();
        assert_eq!(storage.count_roots(collection_id).await.unwrap(), 1);
        assert!(storage
            .add_root(collection_id, "report.pdf", PDF_MIME, source_content)
            .await
            .is_err());
        assert_eq!(storage.count_roots(collection_id).await.unwrap(), 1);
        assert_eq!(
            storage.list_deleted_roots(collection_id).await.unwrap()[0]
                .root
                .id,
            root.id
        );
    }

    #[tokio::test]
    async fn test_two_phase_import() {
        /// One-page PDF with a standard Helvetica text run.
        const TEXT_PDF: &[u8] = include_bytes!("../../tests/fixtures/text.pdf");

        let temp_dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(temp_dir.path()).await.unwrap();
        let (collection_id, _) = storage.create_collection("Two Phase Test").await.unwrap();

        let pdf_path = temp_dir.path().join("test.pdf");
        let pdf_bytes = TEXT_PDF.to_vec();
        std::fs::write(&pdf_path, &pdf_bytes).unwrap();

        let root = storage
            .store_root(&pdf_path, collection_id, PDF_MIME)
            .await
            .unwrap();
        assert_eq!(root.id, Hash::new(&pdf_bytes).to_hex());

        assert!(storage
            .get_root(collection_id, &root.id)
            .await
            .unwrap()
            .is_some());
        assert_eq!(
            storage.page_count(collection_id, &root.id).await.unwrap(),
            None
        );
        assert_eq!(
            storage
                .latest_extraction(collection_id, &root.id)
                .await
                .unwrap(),
            None
        );
        assert_eq!(
            storage.source_bytes(collection_id, &root.id).await.unwrap(),
            Some(pdf_bytes.clone())
        );

        let (mime, source) = storage
            .extraction_input(collection_id, &root.id)
            .await
            .unwrap()
            .expect("root should need extraction");
        assert_eq!(mime, PDF_MIME);
        let registry = crate::parsers::default_registry();
        let (document_parser, format) = registry.parser_for(&mime).unwrap();
        let parsed = document_parser.extract(format, &source).unwrap();
        let (extraction, sources) = parsed.into_parts();
        for source in &sources {
            storage
                .register_link(collection_id, &source.bytes, source.mime)
                .await
                .unwrap();
        }
        let outcome = storage
            .commit_extraction(collection_id, &root.id, &extraction)
            .await
            .unwrap();
        assert!(matches!(outcome, CommitOutcome::Written));

        assert_eq!(
            storage.page_count(collection_id, &root.id).await.unwrap(),
            Some(1)
        );
        let latest = storage
            .latest_extraction(collection_id, &root.id)
            .await
            .unwrap()
            .expect("latest extraction should exist");
        assert_eq!(latest.extraction.page_count(), Some(1));
        assert!(!latest.extraction.project_text().text().is_empty());

        assert!(storage
            .store_root(&pdf_path, collection_id, PDF_MIME)
            .await
            .is_err());
        assert_eq!(storage.count_roots(collection_id).await.unwrap(), 1);
    }

    #[tokio::test]
    async fn test_latest_extraction_does_not_fall_back_when_newest_content_is_missing() {
        let temp_dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(temp_dir.path()).await.unwrap();
        let (collection_id, _) = storage.create_collection("Missing Content").await.unwrap();
        let root = add_root(&storage, collection_id, "doc.pdf", b"source").await;

        let available = extraction(parser("available"), "text", vec![4]);
        storage
            .write_extraction(collection_id, &root.id, &available)
            .await
            .unwrap();

        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        let missing = parser("missing");
        let doc = storage.docs().open(collection_id).await.unwrap().unwrap();
        doc.set_hash(
            storage.author_id(),
            source_extraction_key(&root.id, &missing).into_bytes(),
            Hash::from_bytes([7u8; 32]),
            1,
        )
        .await
        .unwrap();
        doc.close().await.unwrap();

        assert_eq!(
            storage
                .latest_extraction(collection_id, &root.id)
                .await
                .unwrap(),
            None
        );
        assert_eq!(
            storage.page_count(collection_id, &root.id).await.unwrap(),
            None
        );

        let listed = storage
            .list_extractions(collection_id, &root.id)
            .await
            .unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].extraction, available);
    }

    #[tokio::test]
    async fn test_link_is_link_only_and_idempotent() {
        let temp_dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(temp_dir.path()).await.unwrap();
        let (collection_id, _) = storage.create_collection("Links").await.unwrap();

        let bytes = b"image bytes";
        let hash = storage
            .register_link(collection_id, bytes, "image/png")
            .await
            .unwrap();
        assert_eq!(hash, Hash::new(bytes));
        assert_eq!(
            storage
                .register_link(collection_id, bytes, "image/png")
                .await
                .unwrap(),
            hash
        );

        let source_id = hash.to_hex();
        assert_eq!(
            storage.source(collection_id, &source_id).await.unwrap(),
            Some(Source {
                id: source_id.clone(),
                mime: "image/png".to_string(),
            })
        );
        assert_eq!(
            storage
                .source_bytes(collection_id, &source_id)
                .await
                .unwrap(),
            Some(bytes.to_vec())
        );

        assert!(storage.list_roots(collection_id).await.unwrap().is_empty());
        assert_eq!(storage.count_roots(collection_id).await.unwrap(), 0);
        assert_eq!(
            storage
                .latest_extraction(collection_id, &source_id)
                .await
                .unwrap(),
            None
        );

        let (mime, input) = storage
            .extraction_input(collection_id, &source_id)
            .await
            .unwrap()
            .expect("link should need extraction");
        assert_eq!(mime, "image/png");
        assert_eq!(input, bytes);

        let mut child = extraction(parser("image"), "", vec![0]);
        child.links.insert(hash);
        assert!(matches!(
            storage
                .commit_extraction(collection_id, &source_id, &child)
                .await
                .unwrap(),
            CommitOutcome::Written
        ));

        assert_eq!(
            storage
                .latest_extraction(collection_id, &source_id)
                .await
                .unwrap()
                .unwrap()
                .extraction,
            child
        );
        assert_eq!(
            storage
                .extraction_input(collection_id, &source_id)
                .await
                .unwrap(),
            None
        );
        assert!(storage.list_roots(collection_id).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn test_mixed_mime_registration_conflicts() {
        let temp_dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(temp_dir.path()).await.unwrap();
        let (collection_id, _) = storage.create_collection("MIME").await.unwrap();

        let bytes = b"same bytes";
        storage
            .register_link(collection_id, bytes, "image/png")
            .await
            .unwrap();

        // The same source cannot change its MIME type when it becomes a root.
        let err = storage
            .add_root(collection_id, "conflict.pdf", PDF_MIME, bytes)
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("Conflicting MIME"),
            "unexpected error: {err}"
        );
        assert!(storage.list_roots(collection_id).await.unwrap().is_empty());

        // The link's MIME registration is unchanged.
        let source_id = Hash::new(bytes).to_hex();
        assert_eq!(
            storage
                .source(collection_id, &source_id)
                .await
                .unwrap()
                .unwrap()
                .mime,
            "image/png"
        );

        // A different source can be a root, but linking it under another MIME
        // type conflicts without writing the link marker.
        let root = add_root(&storage, collection_id, "document.pdf", b"document bytes").await;
        let err = storage
            .register_link(collection_id, b"document bytes", "image/png")
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("Conflicting MIME"),
            "unexpected error: {err}"
        );
        storage.delete_root(collection_id, &root.id).await.unwrap();
        assert!(storage
            .source(collection_id, &root.id)
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn test_pending_extractions_include_local_roots_and_links() {
        let temp_dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(temp_dir.path()).await.unwrap();
        let (collection_id, _) = storage.create_collection("Pending").await.unwrap();

        let pending_root = add_root(&storage, collection_id, "pending.pdf", b"pending").await;
        let extracted_root = add_root(&storage, collection_id, "done.pdf", b"done").await;
        storage
            .write_extraction(
                collection_id,
                &extracted_root.id,
                &extraction(parser("done"), "done", vec![4]),
            )
            .await
            .unwrap();

        let pending_link = storage
            .register_link(collection_id, b"child", "image/png")
            .await
            .unwrap()
            .to_hex();
        let extracted_link = storage
            .register_link(collection_id, b"child done", "image/png")
            .await
            .unwrap()
            .to_hex();
        storage
            .write_extraction(
                collection_id,
                &extracted_link,
                &extraction(parser("done"), "", vec![0]),
            )
            .await
            .unwrap();

        // A root whose source, MIME, metadata and state all came from a peer
        // is not this node's pending work.
        let peer = storage.docs().author_create().await.unwrap();
        let peer_id =
            write_remote_source(&storage, collection_id, peer, b"peer source", PDF_MIME).await;
        write_root_metadata_entry(
            &storage,
            collection_id,
            peer,
            &peer_id,
            &RootMetadata {
                name: "peer.pdf".to_string(),
                tags: Vec::new(),
                created_at: chrono::Utc::now().to_rfc3339(),
            },
        )
        .await;
        write_root_state_entry(&storage, collection_id, &peer_id, peer, &RootState::Active).await;

        let mut pending = storage.pending_extractions(collection_id).await.unwrap();
        pending.sort();
        let mut expected = vec![
            (pending_root.id.clone(), PDF_MIME.to_string()),
            (pending_link.clone(), "image/png".to_string()),
        ];
        expected.sort();
        assert_eq!(pending, expected);

        storage
            .commit_extraction(
                collection_id,
                &pending_root.id,
                &extraction(parser("done"), "", vec![0]),
            )
            .await
            .unwrap();
        storage
            .commit_extraction(
                collection_id,
                &pending_link,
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

    #[tokio::test]
    async fn test_pending_extractions_follow_local_registration_on_remote_source() {
        let temp_dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(temp_dir.path()).await.unwrap();
        let (collection_id, _) = storage.create_collection("Remote Sources").await.unwrap();
        let peer = storage.docs().author_create().await.unwrap();

        // A local root whose bytes and MIME arrived from a peer still counts
        // as local work because this node wrote the direct membership.
        let root_bytes = b"remote root source";
        let remote_root_id =
            write_remote_source(&storage, collection_id, peer, root_bytes, PDF_MIME).await;
        let root = storage
            .add_root(collection_id, "remote.pdf", PDF_MIME, root_bytes)
            .await
            .unwrap();
        assert_eq!(root.id, remote_root_id);

        // The same holds for a link this node registered locally.
        let link_bytes = b"remote link source";
        let remote_link_id =
            write_remote_source(&storage, collection_id, peer, link_bytes, "image/png").await;
        let link_hash = storage
            .register_link(collection_id, link_bytes, "image/png")
            .await
            .unwrap();
        assert_eq!(link_hash.to_hex(), remote_link_id);

        let mut pending = storage.pending_extractions(collection_id).await.unwrap();
        pending.sort();
        let mut expected = vec![
            (remote_root_id, PDF_MIME.to_string()),
            (remote_link_id, "image/png".to_string()),
        ];
        expected.sort();
        assert_eq!(pending, expected);
    }
}
