//! Collection storage: the original file is the document, iroh syncs it.
//!
//! [`Storage`] owns the iroh endpoint, the blob store and the docs engine, and
//! the collection operations built on top of them: import an original, trash
//! and restore membership, publish and read an extraction result, and read a
//! document's original, evidence and figures. The key layout and the stored
//! record shapes live in the `records` module.
//!
//! Listing a collection is a read of its lightweight entries: membership and
//! result records are small, [`Storage::document_page`] selects one bounded
//! page of them without reading an evidence body, and the record cache keeps
//! the records already parsed keyed by the content hash that produced them, so
//! an unchanged collection entry costs nothing to list again.

mod cache;
mod records;
mod sharing;

use std::collections::{BTreeMap, BinaryHeap};
use std::fs::OpenOptions;
use std::io::{ErrorKind, Write};
use std::path::Path;

use anyhow::{Context, Result};
use futures::Stream;
use iroh::protocol::Router;
use iroh::{Endpoint, EndpointId, RelayMode, SecretKey};
use iroh_blobs::api::blobs::{AddPathOptions, BlobReader};
use iroh_blobs::api::downloader::Downloader;
use iroh_blobs::api::proto::{BlobStatus, ImportMode};
use iroh_blobs::store::fs::FsStore;
use iroh_blobs::BlobFormat;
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

pub use records::{
    blob_hash_from_key, blob_key, doc_key, document_id_from_key, result_key, CollectionMetadata,
    DocumentHead, DocumentRecord, Evidence, FigureRef, Membership, ResultRecord, ResultState,
    BLOB_PREFIX, COLLECTION_KEY, DOC_PREFIX, RESULT_PREFIX,
};
pub use sharing::{
    CollectionSharingStatus, LastSyncSummary, SharingNetwork, SharingStatusError, SharingTracker,
};

use crate::extraction::{Extraction, FailureKind, UnitSet, MAX_ORIGINAL_BYTES};

use cache::RecordCache;

// =============================================================================
// Import
// =============================================================================

/// One file's import outcome: membership is what makes a document exist.
#[derive(Debug, Clone)]
pub struct ImportOutcome {
    /// The document as the collection now records it.
    pub document: DocumentHead,
    /// Whether these bytes were already a member (under any name, trashed or
    /// not) and the import therefore changed nothing.
    pub duplicate: bool,
}

/// What this node decided to do with a document's extraction.
#[derive(Debug, Clone)]
pub enum ExtractionInput {
    /// Nothing to extract: no membership, trashed membership, or a result that
    /// is already published.
    Idle(&'static str),
    /// The stored original is larger than [`MAX_ORIGINAL_BYTES`].
    TooLarge {
        /// The original's size in bytes.
        len: u64,
    },
    /// The original's content has not arrived yet.
    Waiting {
        /// The original blob's hex hash.
        hash: String,
    },
    /// The bytes to extract and the basename they were imported under.
    Source {
        /// The basename, which names the file for the extractor.
        name: String,
        /// The stored bytes, verbatim.
        bytes: Vec<u8>,
    },
}

/// Outcome of publishing a document's extraction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommitOutcome {
    /// The result record was written.
    Written,
    /// No membership record exists for the document.
    NoDocument,
}

// =============================================================================
// Storage
// =============================================================================

/// Storage layer using iroh for P2P content-addressed storage.
///
/// Uses `iroh_docs::Engine` through the Docs protocol wrapper for native event
/// subscriptions, so the collection watcher observes entries as they arrive.
pub struct Storage {
    /// Content-addressed blob storage (originals, evidence, figures, records).
    pub blobs: FsStore,
    /// Docs protocol wrapper containing the Engine.
    docs: Docs,
    /// Gossip protocol for pub/sub (used for P2P sync).
    #[allow(dead_code)]
    gossip: Gossip,
    /// Router for accepting incoming protocol connections.
    router: Router,
    /// Fetches content this peer is missing from other collection peers.
    downloader: Downloader,
    /// Default author ID for this node.
    author_id: AuthorId,
    /// Serializes local membership and result mutations so each observes one
    /// consistent state. Never held across an extraction.
    mutations: tokio::sync::Mutex<()>,
    /// Live sharing state fed by the collection watcher.
    sharing: SharingTracker,
    /// Records already parsed, keyed by the content hash that produced them.
    records: RecordCache,
    /// Whether the endpoint, protocols and blob store have been shut down.
    closed: tokio::sync::Mutex<bool>,
}

/// One bounded page of a collection's documents, ordered by display name.
#[derive(Debug, Clone, Default)]
pub struct DocumentHeadPage {
    /// Documents matching the listing's filter, before pagination.
    pub total: usize,
    /// The requested page, in display order.
    pub heads: Vec<DocumentHead>,
}

/// What a collection's summary needs, read without touching any document body.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CollectionCounts {
    /// Visible members: active documents, and known entries whose membership
    /// record has not arrived yet.
    pub documents: usize,
    /// Total units across the visible documents that report them; `None` when
    /// no visible document reports units.
    pub units: Option<usize>,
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
    /// Initialize storage at the given path.
    ///
    /// Sets up the iroh networking stack and spawns the docs engine.
    pub async fn open(path: &Path) -> Result<Self> {
        std::fs::create_dir_all(path)?;

        let blobs_path = path.join("blobs");
        let docs_path = path.join("docs");

        // Ensure docs directory exists (required by Docs::persistent).
        std::fs::create_dir_all(&docs_path)?;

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

        let gossip = Gossip::builder().spawn(endpoint.clone());

        let blobs_api = (*blobs).clone();
        let docs = Docs::persistent(docs_path)
            .spawn(endpoint.clone(), blobs_api.clone(), gossip.clone())
            .await
            .context("Failed to spawn docs engine")?;

        let blobs_protocol = BlobsProtocol::new(&blobs_api, None);

        // The router is what makes P2P sync work: without it peers can
        // discover this node but cannot establish protocol connections.
        let router = Router::builder(endpoint.clone())
            .accept(BLOBS_ALPN, blobs_protocol)
            .accept(DOCS_ALPN, docs.clone())
            .accept(GOSSIP_ALPN, gossip.clone())
            .spawn();

        let downloader = blobs.downloader(&endpoint);

        let author_id = docs.author_default().await?;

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
            downloader,
            author_id,
            mutations: tokio::sync::Mutex::new(()),
            sharing: SharingTracker::new(),
            records: RecordCache::default(),
            closed: tokio::sync::Mutex::new(false),
        })
    }

    /// Stop the endpoint, the docs engine, gossip and the blob store.
    ///
    /// This is the graceful counterpart of dropping the storage. It stops
    /// accepting connections and running protocols, flushes the stores to disk
    /// and releases the files they hold, so the same data directory can be
    /// opened again in this process — a restart the app can perform without a
    /// process boundary.
    ///
    /// The router shuts its protocols down before it closes the endpoint, and
    /// its handlers stop the docs engine (live sync, downloads and its replica
    /// store), gossip, and the blob store. Content those protocols were still
    /// downloading is not part of the shutdown: a caller stops its own workers
    /// first (see [`crate::AppState::shutdown`]), and unfinished downloads stay
    /// discoverable from the collection's entries.
    ///
    /// Calling this more than once is a no-op. After it returns, the storage
    /// must not be used again.
    pub async fn shutdown(&self) -> Result<()> {
        let mut closed = self.closed.lock().await;
        if *closed {
            return Ok(());
        }
        self.router
            .shutdown()
            .await
            .context("Failed to shut down the iroh router")?;
        *closed = true;
        tracing::info!("Storage shut down");
        Ok(())
    }

    /// The default author ID for this node.
    pub fn author_id(&self) -> AuthorId {
        self.author_id
    }

    /// The docs API, for opening authors and tickets.
    pub fn docs(&self) -> &DocsApi {
        self.docs.api()
    }

    /// Live sharing state for the collection watcher to update.
    pub fn sharing(&self) -> &SharingTracker {
        &self.sharing
    }

    /// Read one collection's current sharing status.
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

    // =========================================================================
    // Blobs
    // =========================================================================

    /// Store bytes and keep them alive for the collection's lifetime.
    ///
    /// Each distinct blob is held by exactly one tag, named by its hash, so
    /// re-storing identical bytes (a repeated record, a figure on two units)
    /// neither adds a tag nor drops the blob. The tag is this node's statement
    /// that the bytes belong to the collection: it covers the window between
    /// writing a blob and publishing the entry that references it, and it keeps
    /// staged and downloaded bytes from being reclaimed, because the blob store
    /// runs no garbage collection.
    ///
    /// Not running one is deliberate: iroh only reclaims safely when the
    /// collection's entries are consulted for protection, and that protection
    /// is not wired here. The consequence is honest and visible: deleting a
    /// collection removes its entries and its index records, but its bytes stay
    /// on disk.
    async fn tag_blob(&self, hash: Hash, hash_and_format: iroh_blobs::HashAndFormat) -> Result<()> {
        self.blobs
            .tags()
            .set(hash.to_string(), hash_and_format)
            .await?;
        Ok(())
    }

    /// Store bytes under the tag that holds them.
    async fn store_blob(&self, data: &[u8]) -> Result<(Hash, u64)> {
        let temp = self.blobs.add_slice(data).temp_tag().await?;
        self.tag_blob(temp.hash(), temp.hash_and_format()).await?;
        Ok((temp.hash(), data.len() as u64))
    }

    /// A blob's complete size, or `None` when its content is not local yet.
    ///
    /// A partially downloaded blob is not readable: iroh keeps it apart from
    /// the complete data, so a caller that wants to read or extract a document
    /// waits until this reports a size.
    async fn blob_size(&self, hash: Hash) -> Result<Option<u64>> {
        match self.blobs.status(hash).await? {
            BlobStatus::Complete { size } => Ok(Some(size)),
            BlobStatus::Partial { .. } | BlobStatus::NotFound => Ok(None),
        }
    }

    /// A blob's complete size in bytes, or `None` when its content is not
    /// local yet.
    ///
    /// This is the cheap form of [`Self::blob`]: it asks the blob store for the
    /// blob's status and reads no bytes, so a caller that only needs to know
    /// whether (and how large) a blob is never materializes it. A partially
    /// downloaded blob reports `None`, exactly as it is not readable.
    pub async fn blob_len(&self, hash_hex: &str) -> Result<Option<u64>> {
        let hash = parse_blob_hash(hash_hex)?;
        self.blob_size(hash).await
    }

    /// A blob's bytes, when its content is complete locally.
    pub async fn blob(&self, hash_hex: &str) -> Result<Option<Vec<u8>>> {
        let hash = parse_blob_hash(hash_hex)?;
        match self.blob_size(hash).await? {
            None => Ok(None),
            Some(_) => Ok(Some(self.blobs.get_bytes(hash).await?.to_vec())),
        }
    }

    /// A blob's bytes, when its content is complete locally.
    async fn blob_by_hash(&self, hash: Hash) -> Result<Option<Vec<u8>>> {
        match self.blob_size(hash).await? {
            None => Ok(None),
            Some(_) => Ok(Some(self.blobs.get_bytes(hash).await?.to_vec())),
        }
    }

    /// Whether a blob's content is complete locally.
    pub async fn blob_available(&self, hash_hex: &str) -> Result<bool> {
        let hash = parse_blob_hash(hash_hex)?;
        Ok(self.blob_size(hash).await?.is_some())
    }

    /// A streaming reader over a blob's bytes.
    ///
    /// Reads through the blob store instead of holding a copy, so a caller
    /// serving an original never materializes a whole file.
    fn blob_reader(&self, hash: Hash) -> BlobReader {
        self.blobs.reader(hash)
    }

    // =========================================================================
    // Content recovery
    // =========================================================================

    /// The content hashes this collection's entries name but this peer does
    /// not hold completely.
    ///
    /// The collection's entries are the durable record of what its members are
    /// made of: every `blob/` entry names one original, evidence or figure
    /// blob, and the `doc/`, `result/` and `collection` records are themselves
    /// blobs. Reading them back tells a peer — including one that was
    /// interrupted mid-download — exactly which content to ask for, with no
    /// job database and no reannouncement by the peer that published them.
    ///
    /// The scan streams the collection's lightweight entries and checks each
    /// named blob's local status once, so the answer is grouped by hash rather
    /// than by document, and a partially downloaded blob is reported as
    /// missing so its download resumes.
    pub async fn missing_content(&self, namespace_id: NamespaceId) -> Result<Vec<Hash>> {
        use futures::StreamExt;

        let Some(doc) = self.open_collection(namespace_id).await? else {
            return Ok(Vec::new());
        };

        let mut named: std::collections::BTreeSet<Hash> = std::collections::BTreeSet::new();

        let query = Query::single_latest_per_key().key_prefix(BLOB_PREFIX);
        let blobs = doc.get_many(query).await?;
        tokio::pin!(blobs);
        while let Some(result) = blobs.next().await {
            let entry = result?;
            let Ok(key) = std::str::from_utf8(entry.key()) else {
                tracing::warn!(key = ?entry.key(), "Ignoring a blob key that is not UTF-8");
                continue;
            };
            let Some(hash) = blob_hash_from_key(key) else {
                continue;
            };
            // A `blob/` entry must point at the blob its key names; one that
            // does not is a broken record, not a request for other content.
            match hash.parse::<Hash>() {
                Ok(hash) if hash == entry.content_hash() => {
                    named.insert(hash);
                }
                _ => tracing::warn!(
                    key,
                    content = %entry.content_hash().to_hex(),
                    "Ignoring a blob entry that does not point at its own hash"
                ),
            }
        }

        for prefix in [DOC_PREFIX, RESULT_PREFIX] {
            let query = Query::single_latest_per_key().key_prefix(prefix);
            let records = doc.get_many(query).await?;
            tokio::pin!(records);
            while let Some(result) = records.next().await {
                named.insert(result?.content_hash());
            }
        }
        if let Some(entry) = doc
            .get_one(Query::single_latest_per_key().key_exact(COLLECTION_KEY))
            .await?
        {
            named.insert(entry.content_hash());
        }
        doc.close().await?;

        let mut missing = Vec::new();
        for hash in named {
            if self.blob_size(hash).await?.is_none() {
                missing.push(hash);
            }
        }
        Ok(missing)
    }

    /// The peers that can serve this collection's content right now.
    ///
    /// These are the peers connected to the collection's live sync — the ones
    /// whose content-ready announcements and sync bursts reach this node — plus
    /// the peers iroh-docs remembers as useful for it across restarts.
    pub async fn content_peers(&self, namespace_id: NamespaceId) -> Result<Vec<EndpointId>> {
        let mut peers = self.sharing.connected_peers(namespace_id).await;

        if let Some(doc) = self.open_collection(namespace_id).await? {
            for bytes in doc.get_sync_peers().await?.unwrap_or_default() {
                let Ok(peer) = EndpointId::from_bytes(&bytes) else {
                    tracing::warn!("Ignoring a stored sync peer whose id is not a key");
                    continue;
                };
                if !peers.contains(&peer) {
                    peers.push(peer);
                }
            }
            doc.close().await?;
        }

        Ok(peers)
    }

    /// Fetch one blob's content from `peers`, resuming a partial download.
    ///
    /// The download is complete when this returns: the blob store verifies
    /// every byte against the hash, so a caller that reads the blob afterwards
    /// reads exactly the content the collection named. A provider that cannot
    /// serve it is reported as an error and leaves the blob as it was, to be
    /// asked for again when peers or content change.
    pub async fn fetch_content(&self, hash: Hash, peers: &[EndpointId]) -> Result<()> {
        self.downloader
            .download(hash, peers.to_vec())
            .await
            .map_err(|error| anyhow::anyhow!("Failed to download {hash}: {error}"))
    }

    // =========================================================================
    // Collections
    // =========================================================================

    /// Create a new collection with the given name.
    pub async fn create_collection(&self, name: &str) -> Result<(NamespaceId, CollectionMetadata)> {
        let metadata = CollectionMetadata {
            name: name.to_string(),
            created_at: chrono::Utc::now().to_rfc3339(),
        };

        let doc = self.docs.api().create().await?;
        let namespace_id = doc.id();

        let metadata_bytes = serde_json::to_vec(&metadata)?;
        let (hash, len) = self.store_blob(&metadata_bytes).await?;
        doc.set_hash(self.author_id, COLLECTION_KEY.to_vec(), hash, len)
            .await?;

        doc.close().await?;

        tracing::info!("Created collection '{}' with id {}", name, namespace_id);

        Ok((namespace_id, metadata))
    }

    /// List every locally registered collection and its metadata when present.
    ///
    /// A registered collection whose metadata has not synced yet is listed
    /// with `None`.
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

    /// Read a collection's display metadata, when its content has synced.
    pub async fn get_collection_metadata(
        &self,
        namespace_id: NamespaceId,
    ) -> Result<Option<CollectionMetadata>> {
        let Some(doc) = self.open_collection(namespace_id).await? else {
            return Ok(None);
        };

        let entry = doc
            .get_one(Query::single_latest_per_key().key_exact(COLLECTION_KEY))
            .await?;
        let metadata = match entry {
            Some(entry) => match self.blob(&entry.content_hash().to_hex()).await? {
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

    /// Delete a collection and its entries.
    pub async fn delete_collection(&self, namespace_id: NamespaceId) -> Result<()> {
        self.docs.api().drop_doc(namespace_id).await?;
        self.sharing.clear(namespace_id).await;
        tracing::info!("Deleted collection {}", namespace_id);
        Ok(())
    }

    /// Generate a collaboration ticket for a collection.
    pub async fn share_collection(&self, namespace_id: NamespaceId) -> Result<String> {
        let doc = self
            .docs
            .api()
            .open(namespace_id)
            .await?
            .context("Collection not found")?;

        let ticket = doc
            .share(ShareMode::Write, AddrInfoOptions::RelayAndAddresses)
            .await?;

        doc.close().await?;

        tracing::info!("Shared collection {} for collaboration", namespace_id);

        Ok(ticket.to_string())
    }

    /// Whether a collection namespace exists locally.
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

    /// Resume live sync for an existing collection with no initial peers.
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

    /// Subscribe to a collection's entry and content events.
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

    // =========================================================================
    // Entry reads
    // =========================================================================

    /// Latest entry per key under `prefix`, keyed by the full key.
    ///
    /// A key that is not UTF-8 names nothing the app can address, so it is
    /// skipped with a warning rather than turned into a lossy key that could
    /// collide with a real one.
    async fn latest_entries(
        &self,
        doc: &iroh_docs::api::Doc,
        prefix: &str,
    ) -> Result<BTreeMap<String, Entry>> {
        use futures::StreamExt;

        let query = Query::single_latest_per_key().key_prefix(prefix);
        let stream = doc.get_many(query).await?;
        tokio::pin!(stream);

        let mut entries = BTreeMap::new();
        while let Some(result) = stream.next().await {
            let entry = result?;
            match std::str::from_utf8(entry.key()) {
                Ok(key) => {
                    entries.insert(key.to_string(), entry);
                }
                Err(_) => tracing::warn!(
                    key = ?entry.key(),
                    "Ignoring a collection entry whose key is not UTF-8"
                ),
            }
        }
        Ok(entries)
    }

    /// A record body, or `None` when its content has not synced yet.
    async fn record_body(&self, hash: Hash) -> Result<Option<Vec<u8>>> {
        self.blob_by_hash(hash).await
    }

    /// A document's membership record, or `None` when it has not synced yet.
    ///
    /// The parsed record is cached under the entry's content hash: an entry's
    /// hash is the identity of its bytes, so an unchanged entry never costs a
    /// second read.
    async fn document_record(&self, entry: Option<&Entry>) -> Result<Option<DocumentRecord>> {
        let Some(entry) = entry else {
            return Ok(None);
        };
        let hash = entry.content_hash();
        if let Some(record) = self.records.document(&hash) {
            return Ok(Some(record));
        }
        let Some(bytes) = self.record_body(hash).await? else {
            return Ok(None);
        };
        let record: DocumentRecord = serde_json::from_slice(&bytes)
            .with_context(|| format!("invalid document record {}", hash.to_hex()))?;
        self.records.put_document(hash, record.clone());
        Ok(Some(record))
    }

    /// A document's result record, or `None` when it has not synced yet.
    async fn result_record(&self, entry: Option<&Entry>) -> Result<Option<ResultRecord>> {
        let Some(entry) = entry else {
            return Ok(None);
        };
        let hash = entry.content_hash();
        if let Some(record) = self.records.result(&hash) {
            return Ok(Some(record));
        }
        let Some(bytes) = self.record_body(hash).await? else {
            return Ok(None);
        };
        let record: ResultRecord = serde_json::from_slice(&bytes)
            .with_context(|| format!("invalid result record {}", hash.to_hex()))?;
        self.records.put_result(hash, record.clone());
        Ok(Some(record))
    }

    /// Build one document's head from its latest entries.
    async fn head_from_entries(
        &self,
        document_id: &str,
        doc_entry: Option<&Entry>,
        result_entry: Option<&Entry>,
    ) -> Result<DocumentHead> {
        let record = self.document_record(doc_entry).await?;

        let result = match result_entry {
            None => ResultState::Pending,
            Some(entry) => {
                let revision = entry.content_hash().to_hex();
                match self.result_record(Some(entry)).await? {
                    None => ResultState::Unknown { revision },
                    Some(ResultRecord::Ready {
                        evidence,
                        mime,
                        units,
                    }) => ResultState::Ready {
                        revision,
                        evidence,
                        mime,
                        units,
                    },
                    Some(ResultRecord::Failed { kind, message }) => ResultState::Failed {
                        revision,
                        kind,
                        message,
                    },
                }
            }
        };

        Ok(DocumentHead {
            id: document_id.to_string(),
            membership_revision: doc_entry.map(|entry| entry.content_hash().to_hex()),
            record,
            result,
        })
    }

    /// Every document the collection records, active and trashed.
    ///
    /// Reads the collection's small membership and result records in one entry
    /// scan each; it never reads evidence text or image bytes. Parsed records
    /// are cached by content hash, so a repeat scan re-reads only the records
    /// whose entries changed.
    pub async fn document_heads(&self, namespace_id: NamespaceId) -> Result<Vec<DocumentHead>> {
        let Some(doc) = self.open_collection(namespace_id).await? else {
            return Ok(Vec::new());
        };
        let docs = self.latest_entries(&doc, DOC_PREFIX).await?;
        let results = self.latest_entries(&doc, RESULT_PREFIX).await?;
        doc.close().await?;

        let mut ids: Vec<&str> = docs
            .keys()
            .filter_map(|key| document_id_from_key(key))
            .collect();
        ids.sort_unstable();
        ids.dedup();

        let mut heads = Vec::with_capacity(ids.len());
        for id in ids {
            let doc_entry = docs.get(&doc_key(id));
            let result_entry = results.get(&result_key(id));
            heads.push(self.head_from_entries(id, doc_entry, result_entry).await?);
        }
        Ok(heads)
    }

    /// One document's head, or `None` when the collection does not record it.
    pub async fn document_head(
        &self,
        namespace_id: NamespaceId,
        document_id: &str,
    ) -> Result<Option<DocumentHead>> {
        let Some(doc) = self.open_collection(namespace_id).await? else {
            return Ok(None);
        };
        let head = self.head_locked(&doc, document_id).await?;
        doc.close().await?;
        Ok(head)
    }

    /// The heads of several documents, in one replica open.
    ///
    /// A sync burst touches many documents at once; reading their records
    /// together keeps the burst from costing one replica open per document.
    pub async fn document_heads_for(
        &self,
        namespace_id: NamespaceId,
        document_ids: &[String],
    ) -> Result<Vec<DocumentHead>> {
        let Some(doc) = self.open_collection(namespace_id).await? else {
            return Ok(Vec::new());
        };
        let mut heads = Vec::with_capacity(document_ids.len());
        for document_id in document_ids {
            if let Some(head) = self.head_locked(&doc, document_id).await? {
                heads.push(head);
            }
        }
        doc.close().await?;
        Ok(heads)
    }

    /// One document's head on an already-open replica.
    async fn head_locked(
        &self,
        doc: &iroh_docs::api::Doc,
        document_id: &str,
    ) -> Result<Option<DocumentHead>> {
        let doc_entry = doc
            .get_one(Query::single_latest_per_key().key_exact(doc_key(document_id).as_bytes()))
            .await?;
        if doc_entry.is_none() {
            return Ok(None);
        }
        let result_entry = doc
            .get_one(Query::single_latest_per_key().key_exact(result_key(document_id).as_bytes()))
            .await?;
        self.head_from_entries(document_id, doc_entry.as_ref(), result_entry.as_ref())
            .await
            .map(Some)
    }

    /// One bounded page of a collection's documents, ordered by display name.
    ///
    /// The page is built from the collection's lightweight entries only:
    /// membership records for the ordering, and one result entry per document
    /// of the returned page. No evidence text and no image bytes are read, and
    /// an unchanged membership record is served from the record cache, so a
    /// warm page of a large collection reads no record bodies at all.
    ///
    /// Selection keeps at most `offset + limit` candidates in memory, so the
    /// page's cost does not grow with the collection beyond the entry scan.
    ///
    /// A document whose membership record has not arrived yet is listed: its
    /// entry is durable, the collection knows the document, and a reader shows
    /// it waiting for content. It has no membership to filter on, so it is
    /// included in the active listing.
    pub async fn document_page(
        &self,
        namespace_id: NamespaceId,
        include_trashed: bool,
        offset: usize,
        limit: usize,
    ) -> Result<DocumentHeadPage> {
        use futures::StreamExt;

        let Some(doc) = self.open_collection(namespace_id).await? else {
            return Ok(DocumentHeadPage::default());
        };

        let capacity = offset.saturating_add(limit);
        let query = Query::single_latest_per_key().key_prefix(DOC_PREFIX);
        let stream = doc.get_many(query).await?;
        tokio::pin!(stream);

        let mut total = 0usize;
        let mut smallest: BinaryHeap<(u8, String, String)> = BinaryHeap::new();
        while let Some(result) = stream.next().await {
            let entry = result?;
            let Ok(key) = std::str::from_utf8(entry.key()) else {
                tracing::warn!(key = ?entry.key(), "Ignoring a document key that is not UTF-8");
                continue;
            };
            let Some(document_id) = document_id_from_key(key) else {
                continue;
            };
            let record = self.document_record(Some(&entry)).await?;
            if !include_trashed && record.as_ref().is_some_and(|record| !record.is_active()) {
                continue;
            }
            total += 1;
            if capacity == 0 {
                continue;
            }
            // Documents whose membership has not arrived have no name yet;
            // they are listed after the named ones rather than ahead of them.
            let sort_key = match &record {
                Some(record) => (0u8, record.name.to_lowercase(), document_id.to_string()),
                None => (1u8, String::new(), document_id.to_string()),
            };
            keep_smallest(&mut smallest, capacity, sort_key);
        }

        let mut selected: Vec<(u8, String, String)> = smallest.into_vec();
        selected.sort_unstable();
        let page = selected
            .into_iter()
            .skip(offset)
            .take(limit)
            .map(|(_, _, document_id)| document_id)
            .collect::<Vec<_>>();

        let mut heads = Vec::with_capacity(page.len());
        for id in &page {
            heads.push(
                self.head_locked(&doc, id)
                    .await?
                    .context("a selected document's membership entry disappeared")?,
            );
        }
        doc.close().await?;

        Ok(DocumentHeadPage { total, heads })
    }

    /// What a collection's summary needs: visible members and their units.
    ///
    /// Reads membership and result records only; no evidence text, no image
    /// bytes. `units` is `None` when no visible document reports units.
    pub async fn collection_counts(&self, namespace_id: NamespaceId) -> Result<CollectionCounts> {
        let Some(doc) = self.open_collection(namespace_id).await? else {
            return Ok(CollectionCounts::default());
        };
        let docs = self.latest_entries(&doc, DOC_PREFIX).await?;
        let results = self.latest_entries(&doc, RESULT_PREFIX).await?;
        doc.close().await?;

        let mut visible = std::collections::HashSet::new();
        for (key, entry) in &docs {
            let Some(document_id) = document_id_from_key(key) else {
                continue;
            };
            let record = self.document_record(Some(entry)).await?;
            if record.as_ref().is_some_and(|record| !record.is_active()) {
                continue;
            }
            visible.insert(document_id.to_string());
        }

        let mut units: Option<usize> = None;
        for (key, entry) in &results {
            let Some(document_id) = document_id_from_key(key) else {
                continue;
            };
            if !visible.contains(document_id) {
                continue;
            }
            if let Some(ResultRecord::Ready {
                units: Some(UnitSet { total, .. }),
                ..
            }) = self.result_record(Some(entry)).await?
            {
                *units.get_or_insert(0) += total as usize;
            }
        }

        Ok(CollectionCounts {
            documents: visible.len(),
            units,
        })
    }

    /// A document's evidence, when its result is ready and its bytes are local.
    pub async fn evidence(
        &self,
        namespace_id: NamespaceId,
        head: &DocumentHead,
    ) -> Result<Option<Evidence>> {
        let Some(evidence_hash) = head.evidence() else {
            return Ok(None);
        };
        let Some(bytes) = self.blob(evidence_hash).await? else {
            return Ok(None);
        };
        let evidence: Evidence = serde_json::from_slice(&bytes).with_context(|| {
            format!(
                "invalid evidence for document {} in collection {namespace_id}",
                head.id
            )
        })?;
        Ok(Some(evidence))
    }

    // =========================================================================
    // Import and membership
    // =========================================================================

    /// Stream one original into the collection and publish its membership.
    ///
    /// The bytes are streamed into the blob store, so a large file is never
    /// held in memory. The `blob/` entry is published first and the `doc/`
    /// entry second: the file is accepted when its membership is durable, and
    /// its extraction follows independently.
    ///
    /// The document's id is the original's hash, so importing identical bytes
    /// again reports the existing member — even when it is trashed — without
    /// renaming or restoring it.
    pub async fn import_original(
        &self,
        namespace_id: NamespaceId,
        path: &Path,
    ) -> Result<ImportOutcome> {
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .with_context(|| format!("Path {} has no file name", path.display()))?;
        let len = tokio::fs::metadata(path)
            .await
            .with_context(|| format!("Failed to read {}'s size", path.display()))?
            .len();
        anyhow::ensure!(
            len <= MAX_ORIGINAL_BYTES,
            "{name} is {len} bytes, larger than the {MAX_ORIGINAL_BYTES}-byte limit"
        );

        let temp = self
            .blobs
            .add_path_with_opts(AddPathOptions {
                path: path.to_path_buf(),
                format: BlobFormat::Raw,
                mode: ImportMode::Copy,
            })
            .temp_tag()
            .await?;
        let hash = temp.hash();
        self.tag_blob(hash, temp.hash_and_format()).await?;
        let len = self
            .blob_size(hash)
            .await?
            .context("an imported original is complete in the blob store")?;

        let _mutation = self.mutations.lock().await;

        let doc = self
            .docs
            .api()
            .open(namespace_id)
            .await?
            .context("Collection not found")?;

        self.reference_blob(&doc, hash, len).await?;

        let document_id = hash.to_hex();
        if let Some(head) = self.head_locked(&doc, &document_id).await? {
            doc.close().await?;
            return Ok(ImportOutcome {
                document: head,
                duplicate: true,
            });
        }

        let record = DocumentRecord {
            name: name.clone(),
            imported_by: self.author_id,
            imported_at: chrono::Utc::now().to_rfc3339(),
            membership: Membership::Active,
        };
        self.write_document_record(&doc, &document_id, &record)
            .await?;
        let head = self
            .head_locked(&doc, &document_id)
            .await?
            .context("newly written membership entry read back as absent")?;
        doc.close().await?;

        tracing::info!(
            document_id = %document_id,
            name = %name,
            "Imported original into {}",
            namespace_id
        );

        Ok(ImportOutcome {
            document: head,
            duplicate: false,
        })
    }

    /// Trash a document: hide it from listings, search and research tools.
    ///
    /// Only the membership record changes; the original, its evidence and its
    /// figures stay in the collection. Trash is reversible, not secure erasure.
    pub async fn trash_document(&self, namespace_id: NamespaceId, document_id: &str) -> Result<()> {
        self.set_membership(namespace_id, document_id, |record| {
            anyhow::ensure!(
                record.is_active(),
                "Document {document_id} is not an active member"
            );
            Ok(Membership::Trashed {
                by: self.author_id,
                at: chrono::Utc::now().to_rfc3339(),
            })
        })
        .await
    }

    /// Restore a trashed document: its evidence is exposed again without
    /// extracting anything.
    pub async fn restore_document(
        &self,
        namespace_id: NamespaceId,
        document_id: &str,
    ) -> Result<()> {
        self.set_membership(namespace_id, document_id, |record| {
            anyhow::ensure!(
                matches!(record.membership, Membership::Trashed { .. }),
                "Document {document_id} is not trashed"
            );
            Ok(Membership::Active)
        })
        .await
    }

    /// Rewrite a document's membership with `change` applied to its record.
    async fn set_membership(
        &self,
        namespace_id: NamespaceId,
        document_id: &str,
        change: impl FnOnce(&DocumentRecord) -> Result<Membership>,
    ) -> Result<()> {
        let _mutation = self.mutations.lock().await;

        let doc = self
            .docs
            .api()
            .open(namespace_id)
            .await?
            .context("Collection not found")?;

        let doc_entry = doc
            .get_one(Query::single_latest_per_key().key_exact(doc_key(document_id).as_bytes()))
            .await?;
        let record: DocumentRecord = self
            .document_record(doc_entry.as_ref())
            .await?
            .with_context(|| format!("Document {document_id} has no readable membership"))?;

        let membership = change(&record)?;
        let updated = DocumentRecord {
            membership,
            ..record
        };
        self.write_document_record(&doc, document_id, &updated)
            .await?;
        doc.close().await?;

        tracing::info!(document_id = %document_id, "Updated membership in {namespace_id}");
        Ok(())
    }

    // =========================================================================
    // Original and extraction reads
    // =========================================================================

    /// A document's original bytes, when it is an active member and the bytes
    /// are complete locally.
    ///
    /// Read independently of extraction: an accepted original can be opened
    /// whether its extraction is pending, failed, or not started. The whole
    /// file is returned, so a caller serving a large original to a client uses
    /// [`Self::original_reader`] instead.
    pub async fn original(
        &self,
        namespace_id: NamespaceId,
        document_id: &str,
    ) -> Result<Option<Vec<u8>>> {
        let Some(head) = self.document_head(namespace_id, document_id).await? else {
            return Ok(None);
        };
        if !head.is_active() {
            return Ok(None);
        }
        self.blob(document_id).await
    }

    /// A streaming reader over a document's original, when it is an active
    /// member and its bytes are complete locally.
    ///
    /// The reader reads through the blob store: serving an original never
    /// materializes the file in memory.
    pub async fn original_reader(
        &self,
        namespace_id: NamespaceId,
        document_id: &str,
    ) -> Result<Option<BlobReader>> {
        let Some(head) = self.document_head(namespace_id, document_id).await? else {
            return Ok(None);
        };
        if !head.is_active() {
            return Ok(None);
        }
        let hash = parse_blob_hash(document_id)?;
        if self.blob_size(hash).await?.is_none() {
            return Ok(None);
        }
        Ok(Some(self.blob_reader(hash)))
    }

    /// The size of a document's stored original, from its validated blob
    /// entry.
    ///
    /// The entry is the collection's statement that these bytes belong to the
    /// document, so its hash must be the key's hash: an entry naming other
    /// content is a broken record, not a smaller document.
    pub async fn original_len(
        &self,
        namespace_id: NamespaceId,
        document_id: &str,
    ) -> Result<Option<u64>> {
        let Some(doc) = self.open_collection(namespace_id).await? else {
            return Ok(None);
        };
        let entry = doc
            .get_one(Query::single_latest_per_key().key_exact(blob_key(document_id).as_bytes()))
            .await?;
        doc.close().await?;
        let Some(entry) = entry else {
            return Ok(None);
        };
        let hash = parse_blob_hash(document_id)?;
        validate_blob_entry(&entry, hash)?;
        Ok(Some(entry.content_len()))
    }

    /// What the pipeline should extract for one document.
    ///
    /// A document is work when it is an active member, has no published
    /// result, and its original's complete bytes are local. A trashed document
    /// is never extracted, and a document that already has a result — ready or
    /// failed — is not re-extracted unless the caller explicitly retries it.
    ///
    /// The size bound comes from the `blob/` entry, so an over-large original
    /// is reported without reading it.
    pub async fn extraction_input(
        &self,
        namespace_id: NamespaceId,
        document_id: &str,
        retry_failed: bool,
    ) -> Result<ExtractionInput> {
        let Some(head) = self.document_head(namespace_id, document_id).await? else {
            return Ok(ExtractionInput::Idle("no membership"));
        };
        let Some(record) = head.record.as_ref() else {
            return Ok(ExtractionInput::Idle("membership content not local"));
        };
        if !record.is_active() {
            return Ok(ExtractionInput::Idle("trashed"));
        }
        match &head.result {
            ResultState::Pending => {}
            ResultState::Failed { .. } if retry_failed => {}
            ResultState::Failed { .. } => return Ok(ExtractionInput::Idle("already failed")),
            _ => return Ok(ExtractionInput::Idle("already has a result")),
        }

        let hash = document_id.to_string();
        let Some(len) = self.original_len(namespace_id, document_id).await? else {
            return Ok(ExtractionInput::Waiting { hash });
        };
        if len > MAX_ORIGINAL_BYTES {
            return Ok(ExtractionInput::TooLarge { len });
        }
        let Some(bytes) = self.blob(&hash).await? else {
            return Ok(ExtractionInput::Waiting { hash });
        };

        Ok(ExtractionInput::Source {
            name: record.name.clone(),
            bytes,
        })
    }

    /// Publish an extraction: figures, then evidence, then the small result.
    ///
    /// Every figure and the evidence blob get their own `blob/` entry before
    /// the result record that names them, so a peer that receives the result
    /// knows exactly which content to fetch. The result record is one entry, so
    /// two peers completing the same document leave one complete outcome.
    ///
    /// The document's membership is never written here: an extraction that
    /// finishes after the document was trashed leaves it trashed.
    pub async fn commit_extraction(
        &self,
        namespace_id: NamespaceId,
        document_id: &str,
        extraction: Extraction,
    ) -> Result<CommitOutcome> {
        let _mutation = self.mutations.lock().await;

        let doc = self
            .docs
            .api()
            .open(namespace_id)
            .await?
            .context("Collection not found")?;

        if self.head_locked(&doc, document_id).await?.is_none() {
            doc.close().await?;
            return Ok(CommitOutcome::NoDocument);
        }

        let mut figures = Vec::with_capacity(extraction.figures.len());
        for figure in extraction.figures {
            let (hash, len) = self.store_blob(&figure.bytes).await?;
            self.reference_blob(&doc, hash, len).await?;
            figures.push(FigureRef {
                blob: hash.to_hex(),
                mime: figure.mime,
                unit: figure.unit,
            });
        }

        let evidence = Evidence {
            text: extraction.text,
            units: extraction.units,
            locations: extraction.locations,
            figures,
            diagnostics: extraction.diagnostics,
        };
        let evidence_bytes = serde_json::to_vec(&evidence)?;
        let (evidence_hash, evidence_len) = self.store_blob(&evidence_bytes).await?;
        self.reference_blob(&doc, evidence_hash, evidence_len)
            .await?;

        let result = ResultRecord::Ready {
            evidence: evidence_hash.to_hex(),
            mime: extraction.mime,
            units: evidence.units,
        };
        self.write_result_record(&doc, document_id, &result).await?;
        doc.close().await?;

        tracing::info!(document_id = %document_id, "Published extraction result");
        Ok(CommitOutcome::Written)
    }

    /// Publish an extraction failure as the document's result.
    ///
    /// An extraction failure is a verdict about the input: it is stored once
    /// and not retried on every restart. It never touches membership.
    pub async fn commit_failure(
        &self,
        namespace_id: NamespaceId,
        document_id: &str,
        kind: FailureKind,
        message: &str,
    ) -> Result<CommitOutcome> {
        let _mutation = self.mutations.lock().await;

        let doc = self
            .docs
            .api()
            .open(namespace_id)
            .await?
            .context("Collection not found")?;

        if self.head_locked(&doc, document_id).await?.is_none() {
            doc.close().await?;
            return Ok(CommitOutcome::NoDocument);
        }

        let result = ResultRecord::Failed {
            kind,
            message: message.to_string(),
        };
        self.write_result_record(&doc, document_id, &result).await?;
        doc.close().await?;

        tracing::info!(document_id = %document_id, "Published extraction failure");
        Ok(CommitOutcome::Written)
    }

    /// A figure's bytes and media type, checked against the document's current
    /// result revision and active membership.
    pub async fn figure(
        &self,
        namespace_id: NamespaceId,
        document_id: &str,
        revision: &str,
        occurrence: usize,
    ) -> Result<Option<FigureRecord>> {
        let Some(head) = self.document_head(namespace_id, document_id).await? else {
            return Ok(None);
        };
        if !head.is_active() || head.revision() != Some(revision) {
            return Ok(None);
        }
        let Some(evidence) = self.evidence(namespace_id, &head).await? else {
            return Ok(None);
        };
        let Some(figure) = evidence.figures.get(occurrence) else {
            return Ok(None);
        };
        let Some(bytes) = self.blob(&figure.blob).await? else {
            return Ok(None);
        };
        Ok(Some(FigureRecord {
            mime: figure.mime.clone(),
            unit: figure.unit,
            bytes,
        }))
    }

    // =========================================================================
    // Entry writes
    // =========================================================================

    /// Publish a `blob/` entry that makes iroh sync and retain `hash`.
    ///
    /// The entry points directly at the blob and carries its length, which is
    /// what asks iroh to sync and retain the bytes. Its key is the blob's own
    /// hash, so an entry naming other content is a broken record: reading one
    /// back validates the pair instead of trusting it.
    async fn reference_blob(&self, doc: &iroh_docs::api::Doc, hash: Hash, len: u64) -> Result<()> {
        let key = blob_key(&hash.to_hex());
        let existing = doc
            .get_one(Query::single_latest_per_key().key_exact(key.as_bytes()))
            .await?;
        if let Some(entry) = existing {
            validate_blob_entry(&entry, hash)?;
            anyhow::ensure!(
                entry.content_len() == len,
                "blob entry {key} is {} bytes, but the blob is {len} bytes",
                entry.content_len()
            );
            return Ok(());
        }
        doc.set_hash(self.author_id, key.into_bytes(), hash, len)
            .await?;
        Ok(())
    }

    /// Write a document's membership record.
    async fn write_document_record(
        &self,
        doc: &iroh_docs::api::Doc,
        document_id: &str,
        record: &DocumentRecord,
    ) -> Result<()> {
        let bytes = serde_json::to_vec(record)?;
        let (hash, len) = self.store_blob(&bytes).await?;
        doc.set_hash(self.author_id, doc_key(document_id).into_bytes(), hash, len)
            .await?;
        Ok(())
    }

    /// Write a document's result record.
    async fn write_result_record(
        &self,
        doc: &iroh_docs::api::Doc,
        document_id: &str,
        result: &ResultRecord,
    ) -> Result<()> {
        let bytes = serde_json::to_vec(result)?;
        let (hash, len) = self.store_blob(&bytes).await?;
        doc.set_hash(
            self.author_id,
            result_key(document_id).into_bytes(),
            hash,
            len,
        )
        .await?;
        Ok(())
    }
}

/// Parse a hex blob hash, reporting a key that is not one.
fn parse_blob_hash(hash_hex: &str) -> Result<Hash> {
    hash_hex
        .parse()
        .with_context(|| format!("{hash_hex} is not a blob hash"))
}

/// Check that a `blob/` entry points at the blob its key names.
///
/// The collection's blobs are addressed by their content hash, so an entry
/// whose content hash differs from the hash in its key is a broken record: its
/// length and its bytes are not the document's.
fn validate_blob_entry(entry: &Entry, hash: Hash) -> Result<()> {
    anyhow::ensure!(
        entry.content_hash() == hash,
        "blob entry {} points at {}, not at itself",
        blob_key(&hash.to_hex()),
        entry.content_hash().to_hex()
    );
    Ok(())
}

/// Keep the `capacity` smallest items of `item` and everything seen so far.
///
/// Selecting a bounded page costs one comparison per candidate and holds at
/// most `capacity` items, so paging does not keep the collection in memory.
fn keep_smallest<T: Ord>(smallest: &mut BinaryHeap<T>, capacity: usize, item: T) {
    if capacity == 0 {
        return;
    }
    if smallest.len() < capacity {
        smallest.push(item);
        return;
    }
    if smallest.peek().is_some_and(|largest| item < *largest) {
        smallest.pop();
        smallest.push(item);
    }
}

/// A figure's bytes with the metadata the evidence recorded for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FigureRecord {
    /// The figure's media type.
    pub mime: String,
    /// The 1-based unit it appears on; `None` for a document-level figure.
    pub unit: Option<u32>,
    /// The encoded image bytes.
    pub bytes: Vec<u8>,
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::extraction::{Diagnostics, Extraction, Location, UnitKind, UnitSet};

    /// A storage over one temporary directory with a collection to work in.
    struct TestStorage {
        _temp: tempfile::TempDir,
        storage: Storage,
        namespace: NamespaceId,
    }

    async fn test_storage() -> TestStorage {
        let temp = tempfile::tempdir().unwrap();
        let storage = Storage::open(&temp.path().join("iroh")).await.unwrap();
        let (namespace, _) = storage.create_collection("Listing").await.unwrap();
        TestStorage {
            _temp: temp,
            storage,
            namespace,
        }
    }

    impl TestStorage {
        /// Import bytes under `name`, as the product path does.
        async fn import(&self, name: &str, bytes: &[u8]) -> String {
            let path = self._temp.path().join(name);
            std::fs::write(&path, bytes).unwrap();
            self.storage
                .import_original(self.namespace, &path)
                .await
                .unwrap()
                .document
                .id
        }

        /// Publish a membership entry whose record content is not local, as a
        /// peer's entry looks before its bytes arrive.
        async fn membership_without_content(&self, name: &str) -> String {
            let document_id = Hash::new(name.as_bytes()).to_hex();
            let record = DocumentRecord {
                name: name.to_string(),
                imported_by: self.storage.author_id(),
                imported_at: chrono::Utc::now().to_rfc3339(),
                membership: Membership::Active,
            };
            let record_bytes = serde_json::to_vec(&record).unwrap();
            let missing = Hash::new(b"record content that has not arrived");

            let doc = self
                .storage
                .docs
                .api()
                .open(self.namespace)
                .await
                .unwrap()
                .unwrap();
            doc.set_hash(
                self.storage.author_id(),
                doc_key(&document_id).into_bytes(),
                missing,
                record_bytes.len() as u64,
            )
            .await
            .unwrap();
            doc.close().await.unwrap();
            document_id
        }
    }

    fn names(page: &DocumentHeadPage) -> Vec<Option<String>> {
        page.heads
            .iter()
            .map(|head| head.record.as_ref().map(|record| record.name.clone()))
            .collect()
    }

    /// A page is ordered by display name, counts everything that matches the
    /// filter, and pages without repeating a document.
    #[tokio::test]
    async fn pages_are_name_ordered_and_bounded() {
        let test = test_storage().await;
        for name in ["delta.txt", "Alpha.txt", "charlie.txt", "bravo.txt"] {
            test.import(name, name.as_bytes()).await;
        }

        let first = test
            .storage
            .document_page(test.namespace, false, 0, 2)
            .await
            .unwrap();
        assert_eq!(first.total, 4, "total counts every match, not the page");
        assert_eq!(
            names(&first),
            vec![Some("Alpha.txt".to_string()), Some("bravo.txt".to_string())],
            "ordering is case-insensitive by name"
        );

        let second = test
            .storage
            .document_page(test.namespace, false, 2, 2)
            .await
            .unwrap();
        assert_eq!(second.total, 4);
        assert_eq!(
            names(&second),
            vec![
                Some("charlie.txt".to_string()),
                Some("delta.txt".to_string())
            ]
        );

        let past_the_end = test
            .storage
            .document_page(test.namespace, false, 10, 5)
            .await
            .unwrap();
        assert_eq!(past_the_end.total, 4);
        assert!(past_the_end.heads.is_empty());

        let none = test
            .storage
            .document_page(test.namespace, false, 0, 0)
            .await
            .unwrap();
        assert_eq!(none.total, 4, "a zero page still counts the collection");
        assert!(none.heads.is_empty());
    }

    /// A known document whose membership content has not arrived is still
    /// listed while it waits; a trashed document only appears when asked for.
    #[tokio::test]
    async fn waiting_content_is_listed_and_trash_is_filtered() {
        let test = test_storage().await;
        test.import("visible.txt", b"visible").await;
        let trashed = test.import("hidden.txt", b"hidden").await;
        let waiting = test.membership_without_content("arriving.txt").await;

        test.storage
            .trash_document(test.namespace, &trashed)
            .await
            .unwrap();

        let active = test
            .storage
            .document_page(test.namespace, false, 0, 10)
            .await
            .unwrap();
        assert_eq!(active.total, 2);
        let listed = active
            .heads
            .iter()
            .map(|head| head.id.as_str())
            .collect::<Vec<_>>();
        assert!(listed.contains(&waiting.as_str()), "{listed:?}");
        assert!(!listed.contains(&trashed.as_str()), "trash is hidden");
        let awaiting = active.heads.iter().find(|head| head.id == waiting).unwrap();
        assert!(
            awaiting.record.is_none(),
            "membership is not invented for content that has not arrived"
        );

        let all = test
            .storage
            .document_page(test.namespace, true, 0, 10)
            .await
            .unwrap();
        assert_eq!(all.total, 3);
    }

    /// Counts cover visible members and their reported units, without reading
    /// any evidence.
    #[tokio::test]
    async fn counts_cover_visible_members_and_units() {
        let test = test_storage().await;
        let first = test.import("first.txt", b"first").await;
        let second = test.import("second.txt", b"second").await;
        let trashed = test.import("third.txt", b"third").await;
        let waiting = test.membership_without_content("arriving.txt").await;

        let extraction = |text: &str, total: u32| Extraction {
            mime: "text/plain".into(),
            text: text.to_string(),
            units: Some(UnitSet {
                kind: UnitKind::Page,
                total,
            }),
            locations: vec![Location {
                number: 1,
                start: 0,
                end: text.len(),
                sheet: None,
            }],
            figures: Vec::new(),
            diagnostics: Diagnostics::default(),
        };
        test.storage
            .commit_extraction(test.namespace, &first, extraction("first", 2))
            .await
            .unwrap();
        test.storage
            .commit_extraction(test.namespace, &second, extraction("second", 3))
            .await
            .unwrap();
        test.storage
            .commit_extraction(test.namespace, &trashed, extraction("third", 5))
            .await
            .unwrap();
        test.storage
            .trash_document(test.namespace, &trashed)
            .await
            .unwrap();

        let counts = test
            .storage
            .collection_counts(test.namespace)
            .await
            .unwrap();
        assert_eq!(
            counts,
            CollectionCounts {
                documents: 3,
                units: Some(5),
            },
            "the trashed document's units are not counted"
        );
        let waiting_head = test
            .storage
            .document_head(test.namespace, &waiting)
            .await
            .unwrap()
            .expect("a waiting document is a known document");
        assert!(waiting_head.record.is_none());
        assert_eq!(waiting_head.result, ResultState::Pending);
    }

    /// A `blob/` entry that names other content is a broken record: the
    /// document's stored size is refused instead of trusted.
    #[tokio::test]
    async fn a_blob_entry_naming_other_content_is_refused() {
        let test = test_storage().await;
        let document_id = test.import("original.txt", b"the original bytes").await;
        assert_eq!(
            test.storage
                .original_len(test.namespace, &document_id)
                .await
                .unwrap(),
            Some(b"the original bytes".len() as u64)
        );

        let doc = test
            .storage
            .docs
            .api()
            .open(test.namespace)
            .await
            .unwrap()
            .unwrap();
        doc.set_hash(
            test.storage.author_id(),
            blob_key(&document_id).into_bytes(),
            Hash::new(b"some other blob"),
            16,
        )
        .await
        .unwrap();
        doc.close().await.unwrap();

        let error = test
            .storage
            .original_len(test.namespace, &document_id)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("points at"), "{error}");
    }

    /// The reader streams the stored original, and a trashed document's
    /// original is not served.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_original_streams_and_trash_hides_it() {
        use tokio::io::AsyncReadExt;

        let test = test_storage().await;
        let bytes = vec![7u8; 200_000];
        let document_id = test.import("large.bin", &bytes).await;

        let mut reader = test
            .storage
            .original_reader(test.namespace, &document_id)
            .await
            .unwrap()
            .expect("the imported original is readable");
        let mut read = Vec::new();
        reader.read_to_end(&mut read).await.unwrap();
        assert_eq!(read, bytes);

        test.storage
            .trash_document(test.namespace, &document_id)
            .await
            .unwrap();
        assert!(test
            .storage
            .original_reader(test.namespace, &document_id)
            .await
            .unwrap()
            .is_none());
    }

    /// Waiting for a collection, dropping it, and forgetting its waits leaves
    /// nothing behind for a later import of the same collection.
    #[tokio::test]
    async fn a_deleted_collection_can_be_recreated_and_used() {
        let test = test_storage().await;
        let document_id = test.import("kept.txt", b"kept").await;
        assert!(test
            .storage
            .document_head(test.namespace, &document_id)
            .await
            .unwrap()
            .is_some());

        test.storage
            .delete_collection(test.namespace)
            .await
            .unwrap();
        assert!(test
            .storage
            .document_head(test.namespace, &document_id)
            .await
            .unwrap()
            .is_none());
        assert!(test
            .storage
            .document_page(test.namespace, true, 0, 10)
            .await
            .unwrap()
            .heads
            .is_empty());
        assert_eq!(
            test.storage
                .collection_counts(test.namespace)
                .await
                .unwrap(),
            CollectionCounts::default()
        );

        // A new collection is independent: the deleted one's documents are
        // gone, and the store still takes work.
        let (other, _) = test
            .storage
            .create_collection("Listing again")
            .await
            .unwrap();
        let path = test._temp.path().join("new.txt");
        std::fs::write(&path, b"new").unwrap();
        let replacement = test
            .storage
            .import_original(other, &path)
            .await
            .unwrap()
            .document
            .id;
        let page = test
            .storage
            .document_page(other, false, 0, 10)
            .await
            .unwrap();
        assert_eq!(page.total, 1);
        assert_eq!(page.heads[0].id, replacement);
        assert!(test
            .storage
            .document_page(test.namespace, true, 0, 10)
            .await
            .unwrap()
            .heads
            .is_empty());
    }

    /// The cache never changes what a caller reads: trash, restore and a
    /// rewritten record are all visible on the next read.
    #[tokio::test]
    async fn membership_changes_are_visible_immediately() {
        let test = test_storage().await;
        let document_id = test.import("doc.txt", b"doc").await;

        let before = test
            .storage
            .document_head(test.namespace, &document_id)
            .await
            .unwrap()
            .unwrap();
        assert!(before.is_active());

        test.storage
            .trash_document(test.namespace, &document_id)
            .await
            .unwrap();
        let trashed = test
            .storage
            .document_head(test.namespace, &document_id)
            .await
            .unwrap()
            .unwrap();
        assert!(!trashed.is_active());

        test.storage
            .restore_document(test.namespace, &document_id)
            .await
            .unwrap();
        let restored = test
            .storage
            .document_head(test.namespace, &document_id)
            .await
            .unwrap()
            .unwrap();
        assert!(restored.is_active());
        assert_eq!(restored.record.unwrap().name, "doc.txt");
    }

    /// Two imports of the same bytes in flight at once leave exactly one
    /// member, and neither renames the other.
    #[tokio::test(flavor = "multi_thread")]
    async fn concurrent_duplicate_imports_leave_one_member() {
        let test = test_storage().await;
        let first_path = test._temp.path().join("first.txt");
        let second_path = test._temp.path().join("second.txt");
        std::fs::write(&first_path, b"the same bytes").unwrap();
        std::fs::write(&second_path, b"the same bytes").unwrap();

        let (first, second) = tokio::join!(
            test.storage.import_original(test.namespace, &first_path),
            test.storage.import_original(test.namespace, &second_path),
        );
        let first = first.unwrap();
        let second = second.unwrap();
        assert_eq!(
            first.document.id, second.document.id,
            "one member per bytes"
        );
        assert_ne!(
            first.duplicate, second.duplicate,
            "exactly one import created the member"
        );
        let imported = if first.duplicate { &second } else { &first };
        let duplicate = if first.duplicate { &first } else { &second };
        assert_eq!(
            duplicate
                .document
                .record
                .as_ref()
                .map(|record| record.name.as_str()),
            imported
                .document
                .record
                .as_ref()
                .map(|record| record.name.as_str()),
            "a duplicate import does not rename the member"
        );

        let page = test
            .storage
            .document_page(test.namespace, true, 0, 10)
            .await
            .unwrap();
        assert_eq!(page.total, 1);
    }

    /// Importing bytes that are already a trashed member reports the member
    /// without restoring it or renaming it.
    #[tokio::test]
    async fn a_duplicate_import_does_not_restore_or_rename() {
        let test = test_storage().await;
        let original = test._temp.path().join("original.txt");
        std::fs::write(&original, b"trashed bytes").unwrap();
        let first = test
            .storage
            .import_original(test.namespace, &original)
            .await
            .unwrap();
        test.storage
            .trash_document(test.namespace, &first.document.id)
            .await
            .unwrap();

        let renamed = test._temp.path().join("renamed.txt");
        std::fs::write(&renamed, b"trashed bytes").unwrap();
        let again = test
            .storage
            .import_original(test.namespace, &renamed)
            .await
            .unwrap();
        assert!(again.duplicate);
        let record = again.document.record.expect("the member's record");
        assert_eq!(record.name, "original.txt");
        assert!(
            !record.is_active(),
            "an import of a trashed member does not restore it"
        );
    }

    /// Waiting for a collection's content is bounded per collection: an
    /// unrestricted timeout here would be a hang, not a slow test.
    #[tokio::test]
    async fn imports_report_membership_before_any_extraction() {
        let test = test_storage().await;
        let outcome = {
            let path = test._temp.path().join("pending.txt");
            std::fs::write(&path, b"pending text").unwrap();
            tokio::time::timeout(
                Duration::from_secs(30),
                test.storage.import_original(test.namespace, &path),
            )
            .await
            .expect("import must not wait for extraction")
            .unwrap()
        };
        assert!(!outcome.duplicate);
        assert_eq!(outcome.document.result, ResultState::Pending);
        assert_eq!(
            outcome
                .document
                .record
                .as_ref()
                .map(|record| record.name.as_str()),
            Some("pending.txt")
        );

        let duplicate = {
            let path = test._temp.path().join("pending.txt");
            tokio::time::timeout(
                Duration::from_secs(30),
                test.storage.import_original(test.namespace, &path),
            )
            .await
            .expect("a duplicate import must not wait")
            .unwrap()
        };
        assert!(duplicate.duplicate);
        assert_eq!(duplicate.document.id, outcome.document.id);
    }

    /// A known blob entry whose content this peer does not hold is what content
    /// recovery asks its peers for, and it stops being missing once the bytes
    /// are here.
    #[tokio::test]
    async fn missing_content_is_read_from_the_collection_entries() {
        let test = test_storage().await;

        let record = DocumentRecord {
            name: "arriving.txt".to_string(),
            imported_by: test.storage.author_id(),
            imported_at: chrono::Utc::now().to_rfc3339(),
            membership: Membership::Active,
        };
        let record_bytes = serde_json::to_vec(&record).unwrap();
        let record_hash = Hash::new(&record_bytes);
        let evidence = b"evidence bytes that have not arrived";
        let evidence_hash = Hash::new(evidence);
        let document_id = record_hash.to_hex();

        // A peer's entries: the `blob/` entry names the evidence, the `doc/`
        // entry names the membership record. Neither body is here yet.
        {
            let doc = test
                .storage
                .docs
                .api()
                .open(test.namespace)
                .await
                .unwrap()
                .unwrap();
            for (key, hash, len) in [
                (
                    blob_key(&evidence_hash.to_hex()),
                    evidence_hash,
                    evidence.len() as u64,
                ),
                (
                    doc_key(&document_id),
                    record_hash,
                    record_bytes.len() as u64,
                ),
            ] {
                doc.set_hash(test.storage.author_id(), key.into_bytes(), hash, len)
                    .await
                    .unwrap();
            }
            doc.close().await.unwrap();
        }

        let missing = test.storage.missing_content(test.namespace).await.unwrap();
        assert!(missing.contains(&evidence_hash), "{missing:?}");
        assert!(missing.contains(&record_hash), "{missing:?}");

        // Both bodies arrive. Nothing changed in the collection; the content
        // is simply here now.
        test.storage
            .blobs
            .add_slice(record_bytes.as_slice())
            .await
            .unwrap();
        test.storage
            .blobs
            .add_slice(evidence.as_slice())
            .await
            .unwrap();
        let still_missing = test.storage.missing_content(test.namespace).await.unwrap();
        assert!(
            still_missing.is_empty(),
            "nothing is missing once the content arrived: {still_missing:?}"
        );
    }

    /// Shutting storage down releases the data directory, so the same path can
    /// be opened again in this process; a repeated shutdown is a no-op.
    #[tokio::test(flavor = "multi_thread")]
    async fn shutdown_releases_the_directory_for_a_reopen() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("iroh");

        let storage = Storage::open(&path).await.unwrap();
        let (namespace, _) = storage.create_collection("Closed").await.unwrap();
        let original = path.join("original.txt");
        std::fs::write(&original, b"bytes that outlive the process").unwrap();
        let document_id = storage
            .import_original(namespace, &original)
            .await
            .unwrap()
            .document
            .id;

        storage.shutdown().await.unwrap();
        storage.shutdown().await.unwrap();
        drop(storage);

        let reopened = Storage::open(&path).await.unwrap();
        assert!(reopened.collection_exists(namespace).await.unwrap());
        let page = reopened
            .document_page(namespace, false, 0, 10)
            .await
            .unwrap();
        assert_eq!(page.total, 1);
        assert_eq!(page.heads[0].id, document_id);
        assert_eq!(
            reopened.blob(&document_id).await.unwrap().as_deref(),
            Some(b"bytes that outlive the process".as_slice()),
            "the original is complete after the shutdown persisted the store"
        );

        reopened.shutdown().await.unwrap();
    }
}
