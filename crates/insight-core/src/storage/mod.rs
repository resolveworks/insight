//! Collection storage: the original file is the document, iroh syncs it.
//!
//! [`Storage`] owns the iroh endpoint, the blob store and the docs engine, and
//! the collection operations built on top of them: import an original, trash
//! and restore membership, publish and read an extraction result, and read a
//! document's original, evidence and figures. The key layout and the stored
//! record shapes live in [`records`].

mod records;
mod sharing;

use std::collections::{BTreeMap, HashMap};
use std::fs::OpenOptions;
use std::io::{ErrorKind, Write};
use std::path::Path;

use anyhow::{Context, Result};
use futures::Stream;
use iroh::protocol::Router;
use iroh::{Endpoint, RelayMode, SecretKey};
use iroh_blobs::api::blobs::AddPathOptions;
use iroh_blobs::store::fs::FsStore;
use iroh_blobs::BlobFormat;
use iroh_blobs::Hash;
use iroh_blobs::api::proto::ImportMode;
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

use crate::extraction::{Extraction, FailureKind, MAX_ORIGINAL_BYTES};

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
    #[allow(dead_code)]
    router: Router,
    /// Default author ID for this node.
    author_id: AuthorId,
    /// Serializes local membership and result mutations so each observes one
    /// consistent state. Never held across an extraction.
    mutations: tokio::sync::Mutex<()>,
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
            author_id,
            mutations: tokio::sync::Mutex::new(()),
            sharing: SharingTracker::new(),
        })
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
    /// The permanent tag is what holds the blob outside any one collection:
    /// dropping a collection releases its entries, and iroh then applies its
    /// own retention to unreferenced blobs.
    async fn store_blob(&self, data: &[u8]) -> Result<Hash> {
        let tag = self.blobs.add_slice(data).await?;
        let hash = tag.hash;
        self.blobs
            .tags()
            .set(hash.to_string(), tag.hash_and_format())
            .await?;
        Ok(hash)
    }

    /// A blob's bytes, when its content is complete locally.
    pub async fn blob(&self, hash_hex: &str) -> Result<Option<Vec<u8>>> {
        let hash: Hash = hash_hex
            .parse()
            .with_context(|| format!("{hash_hex} is not a blob hash"))?;
        if !self.blobs.has(hash).await? {
            return Ok(None);
        }
        Ok(Some(self.blobs.get_bytes(hash).await?.to_vec()))
    }

    /// Whether a blob's content is complete locally.
    pub async fn blob_available(&self, hash_hex: &str) -> Result<bool> {
        let hash: Hash = hash_hex
            .parse()
            .with_context(|| format!("{hash_hex} is not a blob hash"))?;
        Ok(self.blobs.has(hash).await?)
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
        let hash = self.store_blob(&metadata_bytes).await?;
        doc.set_hash(
            self.author_id,
            COLLECTION_KEY.to_vec(),
            hash,
            metadata_bytes.len() as u64,
        )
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
    async fn open_collection(&self, namespace_id: NamespaceId) -> Result<Option<iroh_docs::api::Doc>> {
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
            let key = String::from_utf8_lossy(entry.key()).into_owned();
            entries.insert(key, entry);
        }
        Ok(entries)
    }

    /// Read a record's content, or `None` when it has not synced yet.
    async fn read_record<T: serde::de::DeserializeOwned>(
        &self,
        what: &str,
        entry: Option<&Entry>,
    ) -> Result<Option<T>> {
        let Some(entry) = entry else {
            return Ok(None);
        };
        let Some(bytes) = self.blob(&entry.content_hash().to_hex()).await? else {
            return Ok(None);
        };
        serde_json::from_slice(&bytes)
            .with_context(|| format!("invalid {what} record"))
            .map(Some)
    }

    /// The document id a document or result key names.
    fn keyed_document_id(key: &str) -> Option<&str> {
        document_id_from_key(key)
    }

    /// Build one document's head from its latest entries.
    async fn head_from_entries(
        &self,
        document_id: &str,
        doc_entry: Option<&Entry>,
        result_entry: Option<&Entry>,
    ) -> Result<DocumentHead> {
        let record: Option<DocumentRecord> = self
            .read_record(&format!("document {document_id}"), doc_entry)
            .await?;

        let result = match result_entry {
            None => ResultState::Pending,
            Some(entry) => {
                let revision = entry.content_hash().to_hex();
                match self
                    .read_record::<ResultRecord>(&format!("result {document_id}"), Some(entry))
                    .await?
                {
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
            record,
            result,
        })
    }

    /// Every document the collection records, active and trashed.
    ///
    /// Reads the collection's small membership and result records in one entry
    /// scan each; it never reads evidence text or image bytes.
    pub async fn document_heads(&self, namespace_id: NamespaceId) -> Result<Vec<DocumentHead>> {
        let Some(doc) = self.open_collection(namespace_id).await? else {
            return Ok(Vec::new());
        };
        let docs = self.latest_entries(&doc, DOC_PREFIX).await?;
        let results = self.latest_entries(&doc, RESULT_PREFIX).await?;
        doc.close().await?;

        let mut ids: Vec<&str> = docs
            .keys()
            .filter_map(|key| Self::keyed_document_id(key))
            .collect();
        ids.sort_unstable();
        ids.dedup();

        let mut heads = Vec::with_capacity(ids.len());
        for id in ids {
            let doc_entry = docs.get(&doc_key(id));
            let result_entry = results.get(&result_key(id));
            heads.push(
                self.head_from_entries(id, doc_entry, result_entry)
                    .await?,
            );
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
        let doc_entry = doc
            .get_one(
                Query::single_latest_per_key().key_exact(doc_key(document_id).as_bytes()),
            )
            .await?;
        if doc_entry.is_none() {
            doc.close().await?;
            return Ok(None);
        }
        let result_entry = doc
            .get_one(
                Query::single_latest_per_key().key_exact(result_key(document_id).as_bytes()),
            )
            .await?;
        let head = self
            .head_from_entries(document_id, doc_entry.as_ref(), result_entry.as_ref())
            .await?;
        doc.close().await?;
        Ok(Some(head))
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

        let tag = self
            .blobs
            .add_path_with_opts(AddPathOptions {
                path: path.to_path_buf(),
                format: BlobFormat::Raw,
                mode: ImportMode::Copy,
            })
            .await?;
        let hash = tag.hash;
        self.blobs
            .tags()
            .set(hash.to_string(), tag.hash_and_format())
            .await?;

        let _mutation = self.mutations.lock().await;

        let doc = self
            .docs
            .api()
            .open(namespace_id)
            .await?
            .context("Collection not found")?;

        self.reference_blob(&doc, hash, len).await?;

        let document_id = hash.to_hex();
        let existing = doc
            .get_one(
                Query::single_latest_per_key().key_exact(doc_key(&document_id).as_bytes()),
            )
            .await?;
        if existing.is_some() {
            let head = self
                .document_head_locked(&doc, &document_id)
                .await?
                .context("membership entry read back as absent")?;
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
        self.write_document_record(&doc, &document_id, &record).await?;
        let head = self
            .document_head_locked(&doc, &document_id)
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

    /// Read one document's head on an already-open replica.
    async fn document_head_locked(
        &self,
        doc: &iroh_docs::api::Doc,
        document_id: &str,
    ) -> Result<Option<DocumentHead>> {
        let doc_entry = doc
            .get_one(
                Query::single_latest_per_key().key_exact(doc_key(document_id).as_bytes()),
            )
            .await?;
        if doc_entry.is_none() {
            return Ok(None);
        }
        let result_entry = doc
            .get_one(
                Query::single_latest_per_key().key_exact(result_key(document_id).as_bytes()),
            )
            .await?;
        self.head_from_entries(document_id, doc_entry.as_ref(), result_entry.as_ref())
            .await
            .map(Some)
    }

    /// Trash a document: hide it from listings, search and research tools.
    ///
    /// Only the membership record changes; the original, its evidence and its
    /// figures stay in the collection. Trash is reversible, not secure erasure.
    pub async fn trash_document(
        &self,
        namespace_id: NamespaceId,
        document_id: &str,
    ) -> Result<()> {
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

        let record: DocumentRecord = self
            .read_record(
                &format!("document {document_id}"),
                doc.get_one(
                    Query::single_latest_per_key().key_exact(doc_key(document_id).as_bytes()),
                )
                .await?
                .as_ref(),
            )
            .await?
            .with_context(|| format!("Document {document_id} has no readable membership"))?;

        let membership = change(&record)?;
        let updated = DocumentRecord {
            membership,
            ..record
        };
        self.write_document_record(&doc, document_id, &updated).await?;
        doc.close().await?;

        tracing::info!(document_id = %document_id, "Updated membership in {namespace_id}");
        Ok(())
    }

    // =========================================================================
    // Original and extraction reads
    // =========================================================================

    /// A document's original bytes, when it is an active member and the bytes
    /// are local.
    ///
    /// Read independently of extraction: an accepted original can be opened
    /// whether its extraction is pending, failed, or not started.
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

    /// The size of a document's stored original, from its blob entry.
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
        Ok(entry.map(|entry| entry.content_len()))
    }

    /// What the pipeline should extract for one document.
    ///
    /// A document is work when it is an active member, has no published
    /// result, and its original's bytes are local. A trashed document is never
    /// extracted, and a document that already has a result — ready or failed —
    /// is not re-extracted unless the caller explicitly retries it.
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
        if !self.blob_available(&hash).await? {
            return Ok(ExtractionInput::Waiting { hash });
        }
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

        let exists = doc
            .get_one(
                Query::single_latest_per_key().key_exact(doc_key(document_id).as_bytes()),
            )
            .await?
            .is_some();
        if !exists {
            doc.close().await?;
            return Ok(CommitOutcome::NoDocument);
        }

        let mut figures = Vec::with_capacity(extraction.figures.len());
        for figure in extraction.figures {
            let len = figure.bytes.len() as u64;
            let hash = self.store_blob(&figure.bytes).await?;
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
        let evidence_hash = self.store_blob(&evidence_bytes).await?;
        self.reference_blob(&doc, evidence_hash, evidence_bytes.len() as u64)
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

        let exists = doc
            .get_one(
                Query::single_latest_per_key().key_exact(doc_key(document_id).as_bytes()),
            )
            .await?
            .is_some();
        if !exists {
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
    async fn reference_blob(&self, doc: &iroh_docs::api::Doc, hash: Hash, len: u64) -> Result<()> {
        let key = blob_key(&hash.to_hex());
        let existing = doc
            .get_one(Query::single_latest_per_key().key_exact(key.as_bytes()))
            .await?;
        if existing.is_none() {
            doc.set_hash(self.author_id, key.into_bytes(), hash, len)
                .await?;
        }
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
        let hash = self.store_blob(&bytes).await?;
        doc.set_hash(
            self.author_id,
            doc_key(document_id).into_bytes(),
            hash,
            bytes.len() as u64,
        )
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
        let hash = self.store_blob(&bytes).await?;
        doc.set_hash(
            self.author_id,
            result_key(document_id).into_bytes(),
            hash,
            bytes.len() as u64,
        )
        .await?;
        Ok(())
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

/// The revisions a collection's index should hold: every active document with
/// a published result, and the revision that result was written under.
pub type RevisionHeads = HashMap<String, String>;
