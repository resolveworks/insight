//! Collection storage: the original file is the document, iroh syncs it.
//!
//! [`Storage`] owns the iroh endpoint, the blob store and the docs engine, and
//! the collection operations built on top of them: import an original, trash
//! and restore membership, publish and select an extraction, and read a
//! document's original, evidence and figures. The key layout and the stored
//! record shapes live in the `records` module.
//!
//! An extraction is an independently immutable iroh-blobs `Collection`: its
//! root names the original bytes, the canonical content, the ordered figures
//! and the app metadata that describes them. The collection's `extraction/`
//! entries are the catalog of roots a document has ever produced, and the
//! mutable `selection/` entry names the one the reader presents. Bytes belong to
//! the collection while its catalog entries and retained roots name them, and
//! deleting a collection releases exactly its own tags. Garbage collection is
//! disabled until a compatible iroh-blobs release fixes HashSeq retention, so
//! unreferenced bytes currently remain in the store.
//!
//! Listing a collection is a read of its lightweight entries: membership and
//! selection records are small, and the per-collection projection keeps the
//! parsed records keyed by the content hash that produced them, so an unchanged
//! entry of a large collection costs one entry scan rather than one record
//! read.

mod listing;
mod records;
mod sharing;

use std::collections::HashSet;
use std::fs::OpenOptions;
use std::io::{ErrorKind, Write};
use std::path::Path;

use anyhow::{Context, Result};
use futures::{stream, Stream, StreamExt, TryStreamExt};
use iroh::protocol::Router;
use iroh::{Endpoint, EndpointId, RelayMode, SecretKey};
use iroh_blobs::api::blobs::{AddPathOptions, BlobReader};
use iroh_blobs::api::downloader::Downloader;
use iroh_blobs::api::proto::{BlobStatus, ImportMode};
use iroh_blobs::api::TempTag;
use iroh_blobs::format::collection::Collection;
use iroh_blobs::store::fs::options::Options as FsStoreOptions;
use iroh_blobs::store::fs::FsStore;
use iroh_blobs::{BlobFormat, Hash, HashAndFormat};
use iroh_blobs::{BlobsProtocol, ALPN as BLOBS_ALPN};
use iroh_docs::actor::SyncHandle;
use iroh_docs::api::protocol::{AddrInfoOptions, ShareMode};
use iroh_docs::api::DocsApi;
pub use iroh_docs::engine::LiveEvent;
use iroh_docs::engine::{DefaultAuthorStorage, Engine};
use iroh_docs::net::ALPN as DOCS_ALPN;
use iroh_docs::protocol::Docs;
use iroh_docs::store::{DownloadPolicy, Query, Store as DocsStore};
use iroh_docs::{AuthorId, DocTicket, Entry, NamespaceId};
use iroh_gossip::net::{Gossip, GOSSIP_ALPN};

pub use listing::DocumentHeadPage;
pub use records::{
    doc_key, document_id_from_key, extraction_key, extraction_key_parts, selection_key,
    ArtifactMetadata, CollectionMetadata, DocumentHead, DocumentRecord, Evidence,
    ExtractionVersion, FigureMeta, FigureRef, Membership, ResultState, SelectionRecord,
    COLLECTION_KEY, DOC_PREFIX, EXTRACTION_PREFIX, SELECTION_PREFIX,
};
pub use sharing::{
    CollectionSharingStatus, LastSyncSummary, SharingNetwork, SharingStatusError, SharingTracker,
};

use crate::extraction::Extraction;

use listing::Projections;

// =============================================================================
// Artifact layout and retention
// =============================================================================

/// The extraction collection entry holding the original bytes.
const ORIGINAL_NAME: &str = "original";

/// The extraction collection entry holding the canonical content.
const CONTENT_NAME: &str = "content";

/// The extraction collection entry holding the app metadata.
const METADATA_NAME: &str = "metadata";

/// The prefix of extraction collection entries holding figures.
const FIGURE_PREFIX: &str = "figure/";

/// The tag prefix that retains one namespace's extraction roots.
///
/// Each root is named under this prefix, so deleting a collection releases
/// exactly its own roots and no other collection's. The tag carries the
/// `HashSeq` format, which is what retains the root and the content it names.
fn artifact_prefix(namespace_id: NamespaceId) -> String {
    format!("artifact/{namespace_id}/")
}

/// The tag that retains one extraction root for its collection.
fn artifact_tag(namespace_id: NamespaceId, root: Hash) -> String {
    format!("{}{}", artifact_prefix(namespace_id), root.to_hex())
}

/// The collection entry name of the figure at `occurrence`.
fn figure_name(occurrence: usize) -> String {
    format!("{FIGURE_PREFIX}{occurrence}")
}

// =============================================================================
// Import and publication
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

/// A stored original whose extraction has not been published yet.
///
/// The original's bytes are protected for as long as this value is held. No
/// membership exists until [`Storage::publish_import`] succeeds: a file the
/// extractor rejects is rejected by dropping this value, never by publishing a
/// membership without content.
#[derive(Debug)]
pub struct PreparedImport {
    /// The basename the original was imported under.
    pub name: String,
    /// The original's blob hash, as a hex string. This is the document id.
    pub document_id: String,
    /// The size in bytes of the held original in the blob store.
    pub size: u64,
    /// Whether these bytes were already a member when they were stored.
    pub duplicate: bool,
    /// Keeps the stored original alive until the extraction is published.
    _original: TempTag,
}

/// A local blob held until its collection entry has been published.
struct PendingEntry {
    key: Vec<u8>,
    body: TempTag,
    len: u64,
}

/// One extraction collection as this build reads it.
struct Artifact {
    collection: Collection,
    metadata: ArtifactMetadata,
}

impl Artifact {
    /// One named collection entry's hash.
    fn hash(&self, name: &str) -> Result<Hash> {
        self.collection
            .iter()
            .find(|(entry_name, _)| entry_name == name)
            .map(|(_, hash)| *hash)
            .with_context(|| format!("extraction collection has no {name} entry"))
    }

    /// The original bytes' hash.
    fn original(&self) -> Result<Hash> {
        self.hash(ORIGINAL_NAME)
    }

    /// The canonical content's hash.
    fn content(&self) -> Result<Hash> {
        self.hash(CONTENT_NAME)
    }

    /// Figure references in occurrence order.
    fn figures(&self) -> Result<Vec<FigureRef>> {
        self.metadata
            .figures
            .iter()
            .map(|figure| {
                Ok(FigureRef {
                    blob: self.hash(&figure.name)?.to_hex(),
                    mime: figure.mime.clone(),
                })
            })
            .collect()
    }

    /// Check the collection is internally consistent and belongs to its source.
    fn validate(&self) -> Result<()> {
        let mut names = HashSet::new();
        for (name, _) in self.collection.iter() {
            anyhow::ensure!(
                names.insert(name.as_str()),
                "extraction collection has a duplicate {name} entry"
            );
        }
        for required in [ORIGINAL_NAME, CONTENT_NAME, METADATA_NAME] {
            self.hash(required)?;
        }
        anyhow::ensure!(
            self.original()?.to_hex() == self.metadata.source,
            "extraction metadata names source {}, but its original is {}",
            self.metadata.source,
            self.original()?.to_hex()
        );
        self.content()?;

        let mut figures = HashSet::new();
        for figure in &self.metadata.figures {
            anyhow::ensure!(
                figures.insert(figure.name.as_str()),
                "extraction metadata names figure {} twice",
                figure.name
            );
            self.hash(&figure.name)?;
        }
        for (name, _) in self.collection.iter() {
            if let Some(occurrence) = name.strip_prefix(FIGURE_PREFIX) {
                anyhow::ensure!(
                    figures.contains(name.as_str()),
                    "extraction collection has an unlisted figure {occurrence}"
                );
            }
        }
        Ok(())
    }
}

// =============================================================================
// Storage
// =============================================================================

/// Storage layer using iroh for P2P content-addressed storage.
///
/// Uses `iroh_docs::Engine` through the Docs protocol wrapper for native event
/// subscriptions, so the collection watcher observes entries as they arrive.
pub struct Storage {
    /// Content-addressed blob storage (originals, extraction collections).
    pub blobs: FsStore,
    /// Docs protocol wrapper containing the Engine.
    docs: Docs,
    /// Commit the replica store before acknowledging local writes.
    docs_sync: SyncHandle,
    /// Gossip protocol for pub/sub (used for P2P sync).
    #[allow(dead_code)]
    gossip: Gossip,
    /// Router for accepting incoming protocol connections.
    router: Router,
    /// Fetches content this peer is missing from other collection peers.
    downloader: Downloader,
    /// Default author ID for this node.
    author_id: AuthorId,
    /// Serializes local membership and selection mutations so each observes one
    /// consistent state. Never held across an extraction.
    mutations: tokio::sync::Mutex<()>,
    /// Live sharing state fed by the collection watcher.
    sharing: SharingTracker,
    /// Each collection's lightweight rows, keyed by the entry hashes they were
    /// read from.
    projections: Projections,
    /// Whether the endpoint, protocols and blob store have been shut down.
    closed: tokio::sync::Mutex<bool>,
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
    /// Sets up the iroh networking stack and spawns the docs engine without
    /// garbage collection.
    pub async fn open(path: &Path) -> Result<Self> {
        std::fs::create_dir_all(path)?;

        let blobs_path = path.join("blobs");
        let docs_path = path.join("docs");

        std::fs::create_dir_all(&docs_path)?;

        let mut blobs_options = FsStoreOptions::new(&blobs_path);
        // Re-enable only with fixed HashSeq GC and the docs protection callback:
        // https://github.com/n0-computer/iroh-blobs/pull/317
        blobs_options.gc = None;
        let blobs = FsStore::load_with_opts(blobs_path.join("blobs.db"), blobs_options)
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
        // The protocol builder hides the engine's explicit commit handle.
        let downloader = blobs.downloader(&endpoint);
        let engine = Engine::spawn(
            endpoint.clone(),
            gossip.clone(),
            DocsStore::persistent(docs_path.join("docs.redb"))?,
            blobs_api.clone(),
            downloader.clone(),
            DefaultAuthorStorage::Persistent(docs_path.join("default-author")),
            None,
        )
        .await
        .context("Failed to spawn docs engine")?;
        let docs_sync = engine.sync.clone();
        let docs = Docs::new(engine);

        let blobs_protocol = BlobsProtocol::new(&blobs_api, None);

        // The router is what makes P2P sync work: without it peers can
        // discover this node but cannot establish protocol connections.
        let router = Router::builder(endpoint.clone())
            .accept(BLOBS_ALPN, blobs_protocol)
            .accept(DOCS_ALPN, docs.clone())
            .accept(GOSSIP_ALPN, gossip.clone())
            .spawn();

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
            docs_sync,
            gossip,
            router,
            downloader,
            author_id,
            mutations: tokio::sync::Mutex::new(()),
            sharing: SharingTracker::new(),
            projections: Projections::default(),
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

    /// A blob's bytes, when its content is complete locally.
    pub async fn blob(&self, hash_hex: &str) -> Result<Option<Vec<u8>>> {
        let hash = parse_blob_hash(hash_hex)?;
        self.blob_by_hash(hash).await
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
        Ok(self.original_size(hash_hex).await?.is_some())
    }

    /// A streaming reader over a blob's bytes.
    ///
    /// Reads through the blob store instead of holding a copy, so a caller
    /// serving an original never materializes a whole file.
    fn blob_reader(&self, hash: Hash) -> BlobReader {
        self.blobs.reader(hash)
    }

    // =========================================================================
    // Extraction collections
    // =========================================================================

    /// Whether every byte of an extraction collection is local.
    ///
    /// This is the whole-request completeness the blob store answers for a
    /// `HashSeq`: root, metadata and every named child, not one status at a
    /// time. A collection whose root is here but whose content is not is not
    /// complete.
    pub async fn artifact_complete(&self, root: &str) -> Result<bool> {
        let root = parse_blob_hash(root)?;
        let local = self
            .blobs
            .remote()
            .local(HashAndFormat::hash_seq(root))
            .await?;
        Ok(local.is_complete())
    }

    /// Retain one extraction root for its collection.
    async fn retain_artifact(&self, namespace_id: NamespaceId, root: Hash) -> Result<()> {
        self.blobs
            .tags()
            .set(
                artifact_tag(namespace_id, root),
                HashAndFormat::hash_seq(root),
            )
            .await?;
        Ok(())
    }

    /// Read and validate an extraction collection when all its content is
    /// local.
    async fn read_artifact(&self, root: Hash) -> Result<Option<Artifact>> {
        if !self.artifact_complete(&root.to_hex()).await? {
            return Ok(None);
        }
        let collection = Collection::load(root, self.blobs.as_ref())
            .await
            .with_context(|| format!("invalid extraction collection {root}"))?;
        let metadata_hash = collection
            .iter()
            .find(|(name, _)| name == METADATA_NAME)
            .map(|(_, hash)| *hash)
            .with_context(|| {
                format!("extraction collection {root} has no {METADATA_NAME} entry")
            })?;
        let metadata_bytes = self.blobs.get_bytes(metadata_hash).await?;
        let metadata: ArtifactMetadata = serde_json::from_slice(&metadata_bytes)
            .with_context(|| format!("invalid extraction metadata in {root}"))?;
        let artifact = Artifact {
            collection,
            metadata,
        };
        artifact.validate()?;
        Ok(Some(artifact))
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
        doc.set_download_policy(DownloadPolicy::NothingExcept(Vec::new()))
            .await?;

        let result = self.publish_record(&doc, COLLECTION_KEY, &metadata).await;
        doc.close().await?;
        result?;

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

    /// Delete a collection, its entries and its retained roots.
    ///
    /// Dropping the namespace and releasing its artifact tags makes bytes no
    /// other collection names eligible for reclamation. The bytes remain on
    /// disk while garbage collection is disabled.
    ///
    /// The tags are released last, once the namespace is gone, so no collect
    /// run can observe a collection whose bytes are neither retained nor
    /// referenced by a replica that still exists.
    pub async fn delete_collection(&self, namespace_id: NamespaceId) -> Result<()> {
        let _mutation = self.mutations.lock().await;
        self.docs.api().drop_doc(namespace_id).await?;
        self.docs_sync.flush_store().await?;
        self.sharing.clear(namespace_id).await;
        self.projections.forget(namespace_id);
        let released = self
            .blobs
            .tags()
            .delete_prefix(artifact_prefix(namespace_id))
            .await?;
        self.blobs.sync_db().await?;
        tracing::info!("Deleted collection {namespace_id} ({released} artifact tags released)");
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
        doc.set_download_policy(DownloadPolicy::NothingExcept(Vec::new()))
            .await?;
        let namespace_id = doc.id();
        doc.close().await?;
        self.docs_sync.flush_store().await?;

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
        doc.set_download_policy(DownloadPolicy::NothingExcept(Vec::new()))
            .await?;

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
        doc.set_download_policy(DownloadPolicy::NothingExcept(Vec::new()))
            .await?;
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

    /// Every current entry of a collection, all keys and contexts.
    ///
    /// This is the acquisition worker's input: one lightweight scan names every
    /// record body and extraction root the collection holds, and each entry is
    /// then acquired on its own.
    pub async fn catalog_entries(&self, namespace_id: NamespaceId) -> Result<Vec<Entry>> {
        use futures::StreamExt;

        let Some(doc) = self.open_collection(namespace_id).await? else {
            return Ok(Vec::new());
        };
        let stream = doc.get_many(Query::single_latest_per_key()).await?;
        tokio::pin!(stream);
        let mut entries = Vec::new();
        while let Some(entry) = stream.next().await {
            entries.push(entry?);
        }
        doc.close().await?;
        Ok(entries)
    }

    /// A document's membership record body, or `None` when it has not synced.
    ///
    /// The content hash is the identity of exactly these bytes, so a row built
    /// from this hash can be served again without reading them.
    async fn read_document_record(&self, hash: Hash) -> Result<Option<DocumentRecord>> {
        let Some(bytes) = self.blob_by_hash(hash).await? else {
            return Ok(None);
        };
        let record = serde_json::from_slice(&bytes)
            .with_context(|| format!("invalid document record {}", hash.to_hex()))?;
        Ok(Some(record))
    }

    /// A document's selection record body, or `None` when it has not synced.
    async fn read_selection_record(&self, hash: Hash) -> Result<Option<SelectionRecord>> {
        let Some(bytes) = self.blob_by_hash(hash).await? else {
            return Ok(None);
        };
        let record: SelectionRecord = serde_json::from_slice(&bytes)
            .with_context(|| format!("invalid selection record {}", hash.to_hex()))?;
        Ok(Some(record))
    }

    /// Look up an exact retained root, independently of selection or local
    /// content availability. An unrelated blob in the local store is not a
    /// catalog entry in this collection.
    pub(crate) async fn cataloged_root(
        &self,
        namespace_id: NamespaceId,
        document_id: &str,
        revision: &str,
    ) -> Result<Option<Hash>> {
        let Some(doc) = self.open_collection(namespace_id).await? else {
            return Ok(None);
        };
        let entry = self.extraction_entry(&doc, document_id, revision).await;
        doc.close().await?;
        entry
    }

    async fn extraction_entry(
        &self,
        doc: &iroh_docs::api::Doc,
        document_id: &str,
        revision: &str,
    ) -> Result<Option<Hash>> {
        let key = extraction_key(document_id, revision);
        let Some(entry) = doc
            .get_one(Query::single_latest_per_key().key_exact(key.as_bytes()))
            .await?
        else {
            return Ok(None);
        };
        let root = parse_blob_hash(revision)?;
        anyhow::ensure!(revision == root.to_hex(), "invalid extraction key {key}");
        validate_extraction_entry(&entry, document_id, root).map(Some)
    }

    /// A document's evidence, when its selected extraction is complete locally.
    pub async fn evidence(
        &self,
        namespace_id: NamespaceId,
        head: &DocumentHead,
    ) -> Result<Option<Evidence>> {
        let ResultState::Ready { revision, .. } = &head.result else {
            return Ok(None);
        };
        Ok(self
            .artifact_evidence(namespace_id, &head.id, parse_blob_hash(revision)?)
            .await?
            .map(|(_, evidence)| evidence))
    }

    /// Read the media type and evidence of an already authorized root.
    pub(crate) async fn artifact_evidence(
        &self,
        namespace_id: NamespaceId,
        document_id: &str,
        root: Hash,
    ) -> Result<Option<(String, Evidence)>> {
        let Some(artifact) = self
            .source_artifact(namespace_id, document_id, root)
            .await?
        else {
            return Ok(None);
        };
        let content_hash = artifact.content()?;
        let Some(bytes) = self.blob_by_hash(content_hash).await? else {
            return Ok(None);
        };
        let text = String::from_utf8(bytes)
            .with_context(|| format!("extraction {root} content is not UTF-8"))?;
        let figures = artifact.figures()?;
        Ok(Some((
            artifact.metadata.mime,
            Evidence {
                text,
                figures,
                diagnostics: artifact.metadata.diagnostics,
            },
        )))
    }

    /// Read figure references of an already authorized root, without loading
    /// either the Markdown or the image bytes.
    pub(crate) async fn artifact_figures(
        &self,
        namespace_id: NamespaceId,
        document_id: &str,
        root: Hash,
    ) -> Result<Option<Vec<FigureRef>>> {
        self.source_artifact(namespace_id, document_id, root)
            .await?
            .map(|artifact| artifact.figures())
            .transpose()
    }

    async fn source_artifact(
        &self,
        namespace_id: NamespaceId,
        document_id: &str,
        root: Hash,
    ) -> Result<Option<Artifact>> {
        let Some(artifact) = self.read_artifact(root).await? else {
            return Ok(None);
        };
        anyhow::ensure!(
            artifact.metadata.source == document_id,
            "extraction {root} belongs to {}, not to {document_id} in collection {namespace_id}",
            artifact.metadata.source,
        );
        Ok(Some(artifact))
    }

    /// A figure's bytes and media type from one extraction root of an active
    /// document.
    pub async fn figure(
        &self,
        namespace_id: NamespaceId,
        document_id: &str,
        root: &str,
        occurrence: usize,
    ) -> Result<Option<FigureRecord>> {
        let Some(head) = self.document_head(namespace_id, document_id).await? else {
            return Ok(None);
        };
        if !head.is_active() || head.revision() != Some(root) {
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
            bytes,
        }))
    }

    // =========================================================================
    // Membership
    // =========================================================================

    /// Whether the collection records this document, even if it is trashed or
    /// its membership record body has not arrived yet.
    pub async fn has_document_member(
        &self,
        namespace_id: NamespaceId,
        document_id: &str,
    ) -> Result<bool> {
        let doc = self
            .open_collection(namespace_id)
            .await?
            .context("Collection not found")?;
        let exists = Self::has_membership_entry(&doc, document_id).await;
        doc.close().await?;
        exists
    }

    async fn has_membership_entry(doc: &iroh_docs::api::Doc, document_id: &str) -> Result<bool> {
        Ok(doc
            .get_one(Query::single_latest_per_key().key_exact(doc_key(document_id).as_bytes()))
            .await?
            .is_some())
    }

    /// Trash a document: hide it from listings, search and research tools.
    ///
    /// Only the membership record changes; the original and every extraction
    /// root stay in the collection. Trash is reversible, not secure erasure.
    pub async fn trash_document(&self, namespace_id: NamespaceId, document_id: &str) -> Result<()> {
        let outcomes = self.trash_members(namespace_id, &[document_id]).await?;
        anyhow::ensure!(
            outcomes.into_iter().next().expect("one trash outcome")?,
            "Document {document_id} is not an active member"
        );
        Ok(())
    }

    /// Check and trash members on one replica handle, without consulting the
    /// catalog. The caller limits the batch size to yield between lock holds.
    pub(crate) async fn trash_members(
        &self,
        namespace_id: NamespaceId,
        document_ids: &[&str],
    ) -> Result<Vec<Result<bool>>> {
        let _mutation = self.mutations.lock().await;
        let doc = self
            .open_collection(namespace_id)
            .await?
            .context("Collection not found")?;
        let mut outcomes = Vec::with_capacity(document_ids.len());
        for &id in document_ids {
            // Read the winning record immediately before writing. The lock
            // excludes other local mutations, but not remote inserts.
            outcomes.push(self.trash_member(&doc, id).await);
        }
        if let Err(error) = doc.close().await {
            tracing::error!(%namespace_id, %error, "Closing collection after trashing members failed");
        }
        Ok(outcomes)
    }

    async fn trash_member(&self, doc: &iroh_docs::api::Doc, document_id: &str) -> Result<bool> {
        let Some(mut record) = self.active_member(doc, document_id).await? else {
            return Ok(false);
        };
        record.membership = Membership::Trashed {
            by: self.author_id,
            at: chrono::Utc::now().to_rfc3339(),
        };
        self.publish_record(doc, doc_key(document_id), &record)
            .await?;
        Ok(true)
    }

    /// Restore a trashed document: its selected extraction is exposed again
    /// without extracting anything.
    pub async fn restore_document(
        &self,
        namespace_id: NamespaceId,
        document_id: &str,
    ) -> Result<()> {
        let _mutation = self.mutations.lock().await;
        let doc = self
            .open_collection(namespace_id)
            .await?
            .context("Collection not found")?;
        let result = async {
            let mut record = self
                .member_record(&doc, document_id)
                .await?
                .with_context(|| format!("Document {document_id} has no readable membership"))?;
            anyhow::ensure!(
                matches!(record.membership, Membership::Trashed { .. }),
                "Document {document_id} is not trashed"
            );
            record.membership = Membership::Active;
            self.publish_record(&doc, doc_key(document_id), &record)
                .await?;
            Ok(())
        }
        .await;
        let closed = doc.close().await;
        result?;
        closed
    }

    async fn member_record(
        &self,
        doc: &iroh_docs::api::Doc,
        document_id: &str,
    ) -> Result<Option<DocumentRecord>> {
        let entry = doc
            .get_one(Query::single_latest_per_key().key_exact(doc_key(document_id).as_bytes()))
            .await?;
        match entry {
            Some(entry) => self.read_document_record(entry.content_hash()).await,
            None => Ok(None),
        }
    }

    async fn active_member(
        &self,
        doc: &iroh_docs::api::Doc,
        document_id: &str,
    ) -> Result<Option<DocumentRecord>> {
        Ok(self
            .member_record(doc, document_id)
            .await?
            .filter(DocumentRecord::is_active))
    }

    /// Count active memberships, optionally requiring complete original bytes.
    /// A preview does not authorize or reserve any of these members.
    pub(crate) async fn count_eligible_members(
        &self,
        namespace_id: NamespaceId,
        document_ids: HashSet<String>,
        require_original: bool,
    ) -> Result<usize> {
        const READ_AHEAD: usize = 8;
        let doc = self
            .open_collection(namespace_id)
            .await?
            .context("Collection not found")?;
        let count: Result<usize> = stream::iter(document_ids)
            .map(|id: String| {
                let doc = &doc;
                async move {
                    Ok(self.active_member(doc, &id).await?.is_some()
                        && (!require_original || self.original_size(&id).await?.is_some()))
                }
            })
            .buffer_unordered(READ_AHEAD)
            .try_fold(0, |count, eligible| async move {
                Ok(count + usize::from(eligible))
            })
            .await;
        let closed = doc.close().await;
        let count = count?;
        closed?;
        Ok(count)
    }

    /// Read active membership without reading the selection or any extraction.
    pub(crate) async fn active_document(
        &self,
        namespace_id: NamespaceId,
        document_id: &str,
    ) -> Result<Option<DocumentRecord>> {
        let doc = self
            .open_collection(namespace_id)
            .await?
            .context("Collection not found")?;
        let record = self.active_member(&doc, document_id).await;
        let closed = doc.close().await;
        let record = record?;
        closed?;
        Ok(record)
    }

    // =========================================================================
    // Original reads
    // =========================================================================

    /// The complete original's size in bytes, addressed by its blob hash
    /// without checking collection membership or loading the blob body.
    pub(crate) async fn original_size(&self, id: &str) -> Result<Option<u64>> {
        self.blob_size(parse_blob_hash(id)?).await
    }

    /// A document's original bytes, when it is an active member and the bytes
    /// are complete locally.
    ///
    /// Read independently of extraction: an accepted original can be opened
    /// whether its extraction is pending, selected, or not started. The whole
    /// file is returned, so a caller serving a large original to a client uses
    /// [`crate::research::Research::original`] instead.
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

    /// A streaming reader and size of an authorized source, when local.
    /// A named root was already checked against the exact catalog key. If
    /// complete, validate its source too, but do not require the extraction to
    /// finish downloading to open the independently addressable original.
    pub(crate) async fn source_reader(
        &self,
        namespace_id: NamespaceId,
        document_id: &str,
        root: Option<Hash>,
    ) -> Result<Option<(u64, BlobReader)>> {
        if let Some(root) = root {
            self.source_artifact(namespace_id, document_id, root)
                .await?;
        }
        let hash = parse_blob_hash(document_id)?;
        Ok(self
            .blob_size(hash)
            .await?
            .map(|len| (len, self.blob_reader(hash))))
    }

    // =========================================================================
    // Import and extraction
    // =========================================================================

    /// Store one original and wait for the parser before membership exists.
    ///
    /// The bytes are streamed into the blob store under a temporary hold, so a
    /// large file is never held in memory. The document id is the original's
    /// hash, so importing identical bytes again reports the existing member —
    /// even when it is trashed — without writing anything.
    pub async fn prepare_import(
        &self,
        namespace_id: NamespaceId,
        path: &Path,
    ) -> Result<PreparedImport> {
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .with_context(|| format!("Path {} has no file name", path.display()))?;

        let temp = self
            .blobs
            .add_path_with_opts(AddPathOptions {
                path: path.to_path_buf(),
                format: BlobFormat::Raw,
                mode: ImportMode::Copy,
            })
            .temp_tag()
            .await?;
        let size = self
            .blob_size(temp.hash())
            .await?
            .context("a freshly stored original is complete")?;
        let document_id = temp.hash().to_hex();
        let duplicate = self.has_document_member(namespace_id, &document_id).await?;

        Ok(PreparedImport {
            name,
            document_id,
            size,
            duplicate,
            _original: temp,
        })
    }

    /// Publish a prepared original together with the extraction it produced.
    ///
    /// The extraction is stored first, then membership is written: a file the
    /// extractor rejected never becomes a member. A duplicate import leaves the
    /// existing member, its name, its trash state, its catalog and its selection
    /// untouched.
    pub async fn publish_import(
        &self,
        namespace_id: NamespaceId,
        prepared: PreparedImport,
        extraction: Extraction,
    ) -> Result<ImportOutcome> {
        let PreparedImport {
            name,
            document_id,
            duplicate,
            _original,
            ..
        } = prepared;
        anyhow::ensure!(
            _original.hash().to_hex() == document_id,
            "prepared original {} does not match document {document_id}",
            _original.hash()
        );
        // Write the bulk blobs without the mutation lock, but don't add a
        // catalog entry until the locked membership recheck says we won.
        let stored = if duplicate {
            None
        } else {
            let mime = extraction.mime.clone();
            let (root_hold, len) = self.store_extraction(&document_id, extraction).await?;
            Some((root_hold, len, mime))
        };

        let _mutation = self.mutations.lock().await;
        let doc = self
            .open_collection(namespace_id)
            .await?
            .context("Collection not found")?;

        let result = async {
            let duplicate = Self::has_membership_entry(&doc, &document_id).await?;
            if !duplicate {
                let (root, len, mime) = stored.with_context(|| {
                    format!("previously observed member {document_id} is absent")
                })?;
                let selection = SelectionRecord {
                    root: root.hash().to_hex(),
                    mime,
                };
                let record = DocumentRecord {
                    name,
                    imported_by: self.author_id,
                    imported_at: chrono::Utc::now().to_rfc3339(),
                    membership: Membership::Active,
                };
                let selected = self
                    .stage_record(selection_key(&document_id), &selection)
                    .await?;
                let member = self.stage_record(doc_key(&document_id), &record).await?;
                let artifact = self.stage_artifact(&doc, &document_id, root, len).await?;
                // Membership is the duplicate check. Publish it last so an
                // interruption before selection cannot block a fresh import.
                self.publish_entries(&doc, artifact.into_iter().chain([selected, member]))
                    .await?;
            }

            let document = self
                .head_locked(namespace_id, &doc, &document_id)
                .await?
                .context("newly written membership entry read back as absent")?;
            tracing::info!(%document_id, duplicate, "Published import into {namespace_id}");
            Ok(ImportOutcome {
                document,
                duplicate,
            })
        }
        .await;
        doc.close().await?;
        result
    }

    /// Publish one immutable extraction collection and catalog its root.
    ///
    /// The collection names the original, the canonical content, the ordered
    /// figures and one app metadata record. Publishing never touches membership
    /// or selection: a late extraction of a trashed document stays stored
    /// without making the document visible again.
    ///
    /// The returned root is the collection's `HashSeq` hash. Every completed
    /// run is independently identifiable — even identical output from the same
    /// parser has its own completion time — so two runs leave two cataloged
    /// roots rather than being assumed to be the same artifact.
    pub async fn publish_extraction(
        &self,
        namespace_id: NamespaceId,
        document_id: &str,
        extraction: Extraction,
    ) -> Result<String> {
        let (root_hold, len) = self.store_extraction(document_id, extraction).await?;
        let root = root_hold.hash();
        let _mutation = self.mutations.lock().await;
        let doc = self
            .open_collection(namespace_id)
            .await?
            .context("Collection not found")?;
        let result = async {
            let artifact = self
                .stage_artifact(&doc, document_id, root_hold, len)
                .await?;
            self.publish_entries(&doc, artifact).await?;
            Ok(root.to_hex())
        }
        .await;
        doc.close().await?;
        result
    }

    /// Store the immutable extraction without publishing any collection entries.
    async fn store_extraction(
        &self,
        document_id: &str,
        extraction: Extraction,
    ) -> Result<(TempTag, u64)> {
        let source = parse_blob_hash(document_id)?;
        self.blob_size(source)
            .await?
            .with_context(|| format!("original {document_id} is not complete locally"))?;

        let metadata = ArtifactMetadata {
            source: document_id.to_string(),
            created_at: chrono::Utc::now().to_rfc3339(),
            parser: extraction.parser,
            mime: extraction.mime,
            diagnostics: extraction.diagnostics,
            figures: extraction
                .figures
                .iter()
                .enumerate()
                .map(|(occurrence, figure)| FigureMeta {
                    name: figure_name(occurrence),
                    mime: figure.mime.clone(),
                })
                .collect(),
        };
        let metadata_bytes = serde_json::to_vec(&metadata)?;

        // Hold the children in one batch until the held HashSeq names them.
        let batch = self.blobs.batch().await?;
        let content = batch
            .add_bytes(extraction.text.into_bytes())
            .temp_tag()
            .await?;
        let mut figures = Vec::with_capacity(extraction.figures.len());
        for figure in extraction.figures {
            figures.push(batch.add_bytes(figure.bytes).temp_tag().await?);
        }
        let metadata_hold = batch.add_bytes(metadata_bytes).temp_tag().await?;

        let mut collection = Collection::default();
        collection.push(ORIGINAL_NAME.to_string(), source);
        collection.push(CONTENT_NAME.to_string(), content.hash());
        for (occurrence, figure) in figures.iter().enumerate() {
            collection.push(figure_name(occurrence), figure.hash());
        }
        collection.push(METADATA_NAME.to_string(), metadata_hold.hash());

        let root_hold = collection.store(self.blobs.as_ref()).await?;
        let root_len = self
            .blob_size(root_hold.hash())
            .await?
            .context("a freshly stored extraction root is complete")?;
        Ok((root_hold, root_len))
    }

    /// Select one cataloged extraction root as the document's current result.
    ///
    /// The catalog entry is the collection's statement that this root belongs
    /// to this source, so selecting an uncataloged or mismatched root is an
    /// error. Selection never touches membership.
    pub async fn select_extraction(
        &self,
        namespace_id: NamespaceId,
        document_id: &str,
        root: &str,
    ) -> Result<()> {
        let root = parse_blob_hash(root)?;
        let _mutation = self.mutations.lock().await;

        let doc = self
            .docs
            .api()
            .open(namespace_id)
            .await?
            .context("Collection not found")?;
        self.extraction_entry(&doc, document_id, &root.to_hex())
            .await?
            .with_context(|| format!("extraction {root} is not cataloged for {document_id}"))?;

        let artifact = self
            .source_artifact(namespace_id, document_id, root)
            .await?
            .with_context(|| format!("extraction {root} is not complete locally"))?;
        let selection = SelectionRecord {
            root: root.to_hex(),
            mime: artifact.metadata.mime,
        };
        let result = self
            .publish_record(&doc, selection_key(document_id), &selection)
            .await;
        doc.close().await?;
        result?;

        tracing::info!(document_id = %document_id, root = %root, "Selected extraction");
        Ok(())
    }

    /// One document's saved extractions, newest complete result first. This
    /// reads the artifact metadata but not the Markdown or figure bytes.
    pub async fn extraction_history(
        &self,
        namespace_id: NamespaceId,
        document_id: &str,
    ) -> Result<Vec<ExtractionVersion>> {
        use futures::StreamExt;

        let document_id_hash = parse_blob_hash(document_id)?;
        anyhow::ensure!(
            document_id_hash.to_hex() == document_id,
            "invalid document id"
        );
        let doc = self
            .open_collection(namespace_id)
            .await?
            .context("Collection not found")?;
        let head = self
            .head_locked(namespace_id, &doc, document_id)
            .await?
            .context("Document not found")?;
        let prefix = format!("{EXTRACTION_PREFIX}{document_id}/");
        let stream = doc
            .get_many(Query::single_latest_per_key().key_prefix(prefix.as_bytes()))
            .await?;
        tokio::pin!(stream);
        let mut history = Vec::new();
        while let Some(entry) = stream.next().await {
            let entry = entry?;
            let key = std::str::from_utf8(entry.key()).context("extraction key is not UTF-8")?;
            let (_, revision) = extraction_key_parts(key).context("invalid extraction key")?;
            let root = validate_extraction_entry(&entry, document_id, parse_blob_hash(revision)?)?;
            anyhow::ensure!(revision == root.to_hex(), "invalid extraction key {key}");
            let artifact = self
                .source_artifact(namespace_id, document_id, root)
                .await?;
            let available = artifact.is_some();
            let (created_at, ocr) = artifact.map_or((None, None), |artifact| {
                (
                    Some(artifact.metadata.created_at),
                    Some(artifact.metadata.parser.ocr),
                )
            });
            history.push(ExtractionVersion {
                revision: revision.to_owned(),
                current: head.revision() == Some(revision),
                available,
                created_at,
                ocr,
            });
        }
        doc.close().await?;
        history.sort_unstable_by(|a, b| {
            b.created_at
                .cmp(&a.created_at)
                .then_with(|| a.revision.cmp(&b.revision))
        });
        Ok(history)
    }

    /// Every cataloged `(source, root)` pair in a collection.
    ///
    /// The key is validated against the entry: the root in the key must be the
    /// entry's content, and both the source and the root must be hashes.
    pub async fn extraction_roots(
        &self,
        namespace_id: NamespaceId,
    ) -> Result<Vec<(String, String)>> {
        use futures::StreamExt;

        let Some(doc) = self.open_collection(namespace_id).await? else {
            return Ok(Vec::new());
        };
        let stream = doc
            .get_many(Query::single_latest_per_key().key_prefix(EXTRACTION_PREFIX))
            .await?;
        tokio::pin!(stream);
        let mut roots = Vec::new();
        while let Some(entry) = stream.next().await {
            let entry = entry?;
            let key = std::str::from_utf8(entry.key())
                .with_context(|| format!("extraction key {:?} is not UTF-8", entry.key()))?;
            let Some((source, root)) = extraction_key_parts(key) else {
                tracing::warn!(key, "Ignoring an extraction key that is not source/root");
                continue;
            };
            let root_hash = validate_extraction_entry(&entry, source, parse_blob_hash(root)?)?;
            roots.push((source.to_string(), root_hash.to_hex()));
        }
        doc.close().await?;
        Ok(roots)
    }

    /// Acquire one catalog entry's content.
    ///
    /// An extraction entry is a `HashSeq` root and is fetched as a whole
    /// collection; every other entry is a small metadata body. Local
    /// completeness is checked before any peer is asked. Returns `true` if
    /// the content was incomplete at that check and is now available.
    pub async fn acquire_entry(&self, namespace_id: NamespaceId, entry: Entry) -> Result<bool> {
        let key = std::str::from_utf8(entry.key())
            .with_context(|| format!("entry key {:?} is not UTF-8", entry.key()))?;
        if let Some((source, root)) = extraction_key_parts(key) {
            let root = parse_blob_hash(root)?;
            anyhow::ensure!(
                entry.content_hash() == root,
                "extraction entry {key} names {}, not {root}",
                entry.content_hash()
            );
            return self.acquire_root(namespace_id, source, root).await;
        }
        self.acquire_raw(namespace_id, entry.content_hash()).await
    }

    /// Download one extraction root as a whole and retain it.
    async fn acquire_root(
        &self,
        namespace_id: NamespaceId,
        document_id: &str,
        root: Hash,
    ) -> Result<bool> {
        let was_incomplete = !self.artifact_complete(&root.to_hex()).await?;
        if was_incomplete {
            // Retain before any transfer: a root this collection is acquiring
            // belongs to it even if the download is interrupted.
            self.retain_artifact(namespace_id, root).await?;
            let peers = self.content_peers(namespace_id).await?;
            anyhow::ensure!(
                !peers.is_empty(),
                "no peer can serve extraction {root} of {document_id}"
            );
            let batch = self.blobs.batch().await?;
            let _hold = batch.temp_tag(HashAndFormat::hash_seq(root)).await?;
            self.downloader
                .download(HashAndFormat::hash_seq(root), peers)
                .await
                .with_context(|| format!("failed to download extraction {root}"))?;
            anyhow::ensure!(
                self.artifact_complete(&root.to_hex()).await?,
                "extraction {root} is still incomplete after download"
            );
        }

        let artifact = self
            .read_artifact(root)
            .await?
            .with_context(|| format!("extraction {root} is not complete locally"))?;
        anyhow::ensure!(
            artifact.metadata.source == document_id,
            "extraction {root} belongs to {}, not to {document_id}",
            artifact.metadata.source
        );
        self.retain_artifact(namespace_id, root).await?;
        Ok(was_incomplete)
    }

    /// Fetch one raw metadata body from the collection's peers.
    async fn acquire_raw(&self, namespace_id: NamespaceId, hash: Hash) -> Result<bool> {
        if self.raw_complete(hash).await? {
            return Ok(false);
        }
        let peers = self.content_peers(namespace_id).await?;
        anyhow::ensure!(
            !peers.is_empty(),
            "no peer can serve metadata {hash} in {namespace_id}"
        );
        let batch = self.blobs.batch().await?;
        let _hold = batch.temp_tag(HashAndFormat::raw(hash)).await?;
        self.downloader
            .download(HashAndFormat::raw(hash), peers)
            .await
            .with_context(|| format!("failed to download metadata {hash}"))?;
        anyhow::ensure!(
            self.raw_complete(hash).await?,
            "metadata {hash} is still incomplete after download"
        );
        Ok(true)
    }

    /// Whether one raw blob is complete locally.
    async fn raw_complete(&self, hash: Hash) -> Result<bool> {
        let local = self.blobs.remote().local(HashAndFormat::raw(hash)).await?;
        Ok(local.is_complete())
    }

    // =========================================================================
    // Entry writes
    // =========================================================================

    /// Retain the root and prepare its catalog entry unless already present.
    async fn stage_artifact(
        &self,
        doc: &iroh_docs::api::Doc,
        document_id: &str,
        body: TempTag,
        len: u64,
    ) -> Result<Option<PendingEntry>> {
        let root = body.hash();
        let key = extraction_key(document_id, &root.to_hex());
        let existing = doc
            .get_one(Query::single_latest_per_key().key_exact(key.as_bytes()))
            .await?;
        if let Some(entry) = &existing {
            validate_extraction_entry(entry, document_id, root)?;
            anyhow::ensure!(
                entry.content_len() == len,
                "extraction entry {key} is {} bytes, but the root is {len} bytes",
                entry.content_len()
            );
        }
        self.retain_artifact(doc.id(), root).await?;
        Ok(existing.is_none().then(|| PendingEntry {
            key: key.into_bytes(),
            body,
            len,
        }))
    }

    async fn stage_record(
        &self,
        key: impl Into<Vec<u8>>,
        record: &impl serde::Serialize,
    ) -> Result<PendingEntry> {
        let bytes = serde_json::to_vec(record)?;
        let len = bytes.len() as u64;
        let body = self.blobs.add_bytes(bytes).temp_tag().await?;
        Ok(PendingEntry {
            key: key.into(),
            body,
            len,
        })
    }

    async fn publish_record(
        &self,
        doc: &iroh_docs::api::Doc,
        key: impl Into<Vec<u8>>,
        record: &impl serde::Serialize,
    ) -> Result<()> {
        let entry = self.stage_record(key, record).await?;
        self.publish_entries(doc, [entry]).await
    }

    /// Both stores acknowledge writes inside open transactions. Commit all
    /// bodies and tags before exposing their hashes, then commit the entries
    /// before returning success. This orders the stores; it isn't atomic.
    async fn publish_entries(
        &self,
        doc: &iroh_docs::api::Doc,
        entries: impl IntoIterator<Item = PendingEntry>,
    ) -> Result<()> {
        self.blobs
            .sync_db()
            .await
            .context("committing published blobs")?;
        for entry in entries {
            doc.set_hash(self.author_id, entry.key, entry.body.hash(), entry.len)
                .await?;
        }
        self.docs_sync
            .flush_store()
            .await
            .context("committing collection entries")
    }
}

/// Parse a hex blob hash, reporting a key that is not one.
fn parse_blob_hash(hash_hex: &str) -> Result<Hash> {
    hash_hex
        .parse()
        .with_context(|| format!("{hash_hex} is not a blob hash"))
}

/// Check that an extraction entry names exactly the source and root its key
/// says it does.
///
/// The entry's content is the root collection and its key names both the
/// source and that root, so an entry whose content differs is a broken record:
/// its bytes are not that root.
fn validate_extraction_entry(entry: &Entry, source: &str, root: Hash) -> Result<Hash> {
    parse_blob_hash(source).with_context(|| format!("extraction source {source} is not a hash"))?;
    anyhow::ensure!(
        entry.content_hash() == root,
        "extraction entry {} names {}, not {root}",
        extraction_key(source, &root.to_hex()),
        entry.content_hash()
    );
    Ok(root)
}

/// A figure's bytes with the metadata the extraction recorded for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FigureRecord {
    /// The figure's media type.
    pub mime: String,
    /// The encoded image bytes.
    pub bytes: Vec<u8>,
}

#[cfg(test)]
mod tests {
    use futures::StreamExt;

    use super::*;
    use crate::extraction::{Diagnostics, Extraction};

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

    fn extraction(text: &str, mime: &str) -> Extraction {
        Extraction {
            parser: Default::default(),
            mime: mime.to_string(),
            text: text.to_string(),
            figures: Vec::new(),
            diagnostics: Diagnostics::default(),
        }
    }

    impl TestStorage {
        /// Store `bytes` under `name` and publish the extraction.
        async fn import(&self, name: &str, bytes: &[u8]) -> String {
            let path = self._temp.path().join(name);
            std::fs::write(&path, bytes).unwrap();
            let prepared = self
                .storage
                .prepare_import(self.namespace, &path)
                .await
                .unwrap();
            self.storage
                .publish_import(
                    self.namespace,
                    prepared,
                    extraction(std::str::from_utf8(bytes).unwrap(), "text/plain"),
                )
                .await
                .unwrap()
                .document
                .id
        }

        async fn tag_count(&self, namespace: NamespaceId) -> usize {
            self.storage
                .blobs
                .tags()
                .list_prefix(artifact_prefix(namespace))
                .await
                .unwrap()
                .count()
                .await
        }
    }

    /// A published extraction is the default selection; another root coexists
    /// in the catalog without changing what the reader presents until selected.
    #[tokio::test]
    async fn selection_defaults_and_coexists_with_historical_roots() {
        let test = test_storage().await;
        let path = test._temp.path().join("doc.txt");
        std::fs::write(&path, b"original").unwrap();
        let prepared = test
            .storage
            .prepare_import(test.namespace, &path)
            .await
            .unwrap();
        let document_id = prepared.document_id.clone();
        let imported = test
            .storage
            .publish_import(
                test.namespace,
                prepared,
                extraction("first text", "text/plain"),
            )
            .await
            .unwrap();
        assert!(!imported.duplicate);
        let first = match imported.document.result {
            ResultState::Ready { revision, .. } => revision,
            other => panic!("expected Ready, got {other:?}"),
        };

        let second = test
            .storage
            .publish_extraction(
                test.namespace,
                &document_id,
                extraction("second text", "text/markdown"),
            )
            .await
            .unwrap();
        assert_ne!(first, second, "different content has a different root");

        let head = test
            .storage
            .document_head(test.namespace, &document_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            head.result,
            ResultState::Ready {
                revision: first.clone(),
                mime: "text/plain".to_string()
            },
            "publishing alone does not change the selection"
        );

        let roots = test.storage.extraction_roots(test.namespace).await.unwrap();
        assert_eq!(roots.len(), 2, "{roots:?}");
        assert!(roots.contains(&(document_id.clone(), first.clone())));
        assert!(roots.contains(&(document_id.clone(), second.clone())));

        test.storage
            .select_extraction(test.namespace, &document_id, &second)
            .await
            .unwrap();
        let head = test
            .storage
            .document_head(test.namespace, &document_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            head.result,
            ResultState::Ready {
                revision: second.clone(),
                mime: "text/markdown".to_string()
            }
        );
        let evidence = test
            .storage
            .evidence(test.namespace, &head)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(evidence.text, "second text");

        test.storage
            .select_extraction(test.namespace, &document_id, &first)
            .await
            .unwrap();
        assert!(test.storage.artifact_complete(&second).await.unwrap());
    }

    /// Preparation measures the held bytes and does not create membership.
    #[tokio::test]
    async fn a_prepared_import_holds_the_stored_original_without_membership() {
        let test = test_storage().await;
        let path = test._temp.path().join("rejected.txt");
        std::fs::write(&path, b"rejected").unwrap();
        let prepared = test
            .storage
            .prepare_import(test.namespace, &path)
            .await
            .unwrap();
        let document_id = &prepared.document_id;
        assert!(!prepared.duplicate);
        std::fs::write(&path, b"different bytes at the picker path").unwrap();
        assert_eq!(prepared.size, b"rejected".len() as u64);
        assert_eq!(
            test.storage.original_size(document_id).await.unwrap(),
            Some(prepared.size)
        );
        assert_eq!(
            test.storage.blob(document_id).await.unwrap().unwrap(),
            b"rejected"
        );
        assert!(!test
            .storage
            .has_document_member(test.namespace, document_id)
            .await
            .unwrap());

        assert!(test
            .storage
            .document_head(test.namespace, document_id)
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn a_membership_entry_counts_before_its_body_arrives() {
        let test = test_storage().await;
        let body = b"membership record held by a peer";
        let document_id = Hash::new(b"original").to_hex();
        let doc = test
            .storage
            .docs()
            .open(test.namespace)
            .await
            .unwrap()
            .unwrap();
        doc.set_hash(
            test.storage.author_id(),
            doc_key(&document_id).into_bytes(),
            Hash::new(body),
            body.len() as u64,
        )
        .await
        .unwrap();
        doc.close().await.unwrap();

        assert!(test
            .storage
            .has_document_member(test.namespace, &document_id)
            .await
            .unwrap());
        let head = test
            .storage
            .document_head(test.namespace, &document_id)
            .await
            .unwrap()
            .unwrap();
        assert!(head.record.is_none());
    }

    /// Retained roots are scoped to their collection, and deleting a collection
    /// releases only its own.
    #[tokio::test]
    async fn retained_roots_are_scoped_to_their_collection() {
        let test = test_storage().await;
        let (other, _) = test.storage.create_collection("Other").await.unwrap();
        test.import("first.txt", b"first").await;
        let other_path = test._temp.path().join("second.txt");
        std::fs::write(&other_path, b"second").unwrap();
        let prepared = test
            .storage
            .prepare_import(other, &other_path)
            .await
            .unwrap();
        test.storage
            .publish_import(other, prepared, extraction("second", "text/plain"))
            .await
            .unwrap();

        assert_eq!(test.tag_count(test.namespace).await, 1);
        assert_eq!(test.tag_count(other).await, 1);

        test.storage.delete_collection(other).await.unwrap();
        assert_eq!(test.tag_count(other).await, 0);
        assert_eq!(
            test.tag_count(test.namespace).await,
            1,
            "deleting one collection does not release another's roots"
        );
        assert!(test
            .storage
            .extraction_roots(other)
            .await
            .unwrap()
            .is_empty());
    }

    /// An extraction that finishes after the document was trashed stores its
    /// root and selection without making the document visible again.
    #[tokio::test]
    async fn a_late_extraction_does_not_restore_a_trashed_document() {
        let test = test_storage().await;
        let document_id = test.import("hidden.txt", b"hidden bytes").await;
        test.storage
            .trash_document(test.namespace, &document_id)
            .await
            .unwrap();

        let root = test
            .storage
            .publish_extraction(
                test.namespace,
                &document_id,
                extraction("hidden text", "text/plain"),
            )
            .await
            .unwrap();
        test.storage
            .select_extraction(test.namespace, &document_id, &root)
            .await
            .unwrap();

        let head = test
            .storage
            .document_head(test.namespace, &document_id)
            .await
            .unwrap()
            .unwrap();
        assert!(!head.is_active(), "late extraction must not restore");
        assert_eq!(head.revision(), Some(root.as_str()));
        assert_eq!(
            test.storage
                .document_page(test.namespace, false, 0, 10)
                .await
                .unwrap()
                .total,
            0
        );
    }

    /// Two runs with the same source, parser and output are still separate
    /// immutable artifacts, with individually addressable figure occurrences.
    #[tokio::test]
    async fn independent_runs_are_cataloged() {
        let test = test_storage().await;
        let document_id = test.import("doc.txt", b"original").await;

        let figure = crate::extraction::ExtractedFigure {
            bytes: b"same figure bytes".to_vec(),
            mime: "image/png".to_string(),
        };
        let mut run = extraction("same text", "text/plain");
        run.figures = vec![figure.clone(), figure];

        let first = test
            .storage
            .publish_extraction(test.namespace, &document_id, run.clone())
            .await
            .unwrap();
        let second = test
            .storage
            .publish_extraction(test.namespace, &document_id, run)
            .await
            .unwrap();
        assert_ne!(
            first, second,
            "each completed run is independently identifiable"
        );

        let roots = test.storage.extraction_roots(test.namespace).await.unwrap();
        assert_eq!(
            roots.len(),
            3,
            "initial extraction and both explicit runs: {roots:?}"
        );
        assert!(roots.contains(&(document_id.clone(), first.clone())));
        assert!(roots.contains(&(document_id.clone(), second.clone())));
        assert!(test.storage.artifact_complete(&first).await.unwrap());
        assert!(test.storage.artifact_complete(&second).await.unwrap());

        let artifact = Collection::load(
            parse_blob_hash(&first).unwrap(),
            test.storage.blobs.as_ref(),
        )
        .await
        .unwrap();
        let (_, original) = artifact.iter().find(|(key, _)| key == "original").unwrap();
        assert_eq!(original.to_hex(), document_id);
        test.storage
            .select_extraction(test.namespace, &document_id, &first)
            .await
            .unwrap();
        assert_eq!(
            test.storage
                .figure(test.namespace, &document_id, &first, 1)
                .await
                .unwrap()
                .unwrap()
                .bytes,
            b"same figure bytes"
        );
    }

    /// A duplicate import reports the existing member without renaming it,
    /// restoring it, replacing its selection, or adding another catalog root.
    #[tokio::test]
    async fn a_duplicate_import_changes_nothing() {
        let test = test_storage().await;
        let original = test._temp.path().join("original.txt");
        let renamed = test._temp.path().join("renamed.txt");
        std::fs::write(&original, b"trashed bytes").unwrap();
        std::fs::write(&renamed, b"trashed bytes").unwrap();
        let stale = test
            .storage
            .prepare_import(test.namespace, &renamed)
            .await
            .unwrap();
        assert!(!stale.duplicate, "no membership existed at preparation");
        let first = test
            .storage
            .prepare_import(test.namespace, &original)
            .await
            .unwrap();
        let document_id = first.document_id.clone();
        let published = test
            .storage
            .publish_import(test.namespace, first, extraction("text", "text/plain"))
            .await
            .unwrap();
        assert!(!published.duplicate);
        let root = published
            .document
            .revision()
            .expect("first selection")
            .to_owned();
        test.storage
            .trash_document(test.namespace, &document_id)
            .await
            .unwrap();

        assert!(test
            .storage
            .has_document_member(test.namespace, &document_id)
            .await
            .unwrap());
        let again = test
            .storage
            .prepare_import(test.namespace, &renamed)
            .await
            .unwrap();
        assert!(again.duplicate, "preparation sees even a trashed member");

        for prepared in [again, stale] {
            let outcome = test
                .storage
                .publish_import(
                    test.namespace,
                    prepared,
                    extraction("other text", "text/markdown"),
                )
                .await
                .unwrap();
            assert!(outcome.duplicate);
            let record = outcome
                .document
                .record
                .as_ref()
                .expect("the member's record");
            assert_eq!(record.name, "original.txt", "a duplicate does not rename");
            assert!(!record.is_active(), "a duplicate does not restore");
            assert_eq!(
                outcome.document.revision(),
                Some(root.as_str()),
                "a duplicate does not replace the selection"
            );
            assert_eq!(
                test.storage.extraction_roots(test.namespace).await.unwrap(),
                [(document_id.clone(), root.clone())],
                "a duplicate does not add a catalog entry"
            );
        }
    }
}
