//! What a collection's bytes are worth, and when they are worth nothing.
//!
//! A collection's original, evidence and figure bytes belong to it for its
//! lifetime: an active document's bytes stay, a trashed document's bytes stay,
//! and bytes an interrupted write staged but never published stay until the
//! collection is deleted. What no collection names is collected — including a
//! deleted collection's bytes, and the record bodies a newer entry superseded.
//!
//! Everything here goes through public operations: [`Storage`], its blob store
//! and its docs engine. A test arranges an interrupted publication by asking a
//! read-only replica to write, which fails after the bytes are staged and
//! before any entry names them; the retention contract is then observed through
//! [`Storage::blob_len`], which reports the bytes the store still holds.
//!
//! Collecting runs on an interval, so a test that needs "a collect run has
//! happened" stores an unreferenced blob and waits for it to be reclaimed. That
//! marks a moment after which every protection a live collection has was
//! consulted, without any test-only API and without asserting on timing.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use insight_core::extraction::{
    Diagnostics, ExtractedFigure, Extraction, Location, UnitKind, UnitSet,
};
use insight_core::storage::CommitOutcome;
use insight_core::Storage;
use iroh_blobs::Hash;
use iroh_docs::api::protocol::{AddrInfoOptions, ShareMode};
use iroh_docs::NamespaceId;

/// How often these stores collect unreferenced bytes.
const COLLECT_INTERVAL: Duration = Duration::from_millis(100);

/// How long an observable retention change may take.
const WAIT: Duration = Duration::from_secs(120);

/// A storage over one data directory with a short collect interval.
struct Store {
    storage: Storage,
}

impl Store {
    async fn open(data_dir: &Path) -> Self {
        let storage = Storage::open_with_gc_interval(&data_dir.join("iroh"), COLLECT_INTERVAL)
            .await
            .unwrap();
        Self { storage }
    }

    /// The bytes the store holds for `hash`, if it still holds them.
    async fn bytes(&self, hash_hex: &str) -> Option<u64> {
        self.storage.blob_len(hash_hex).await.unwrap()
    }

    /// Whether the store holds the content `hash` names.
    async fn holds(&self, hash: &Hash) -> bool {
        self.bytes(&hash.to_hex()).await.is_some()
    }

    /// Store bytes the store has no other reason to keep.
    ///
    /// Dropping the store's in-process hold leaves the bytes unreferenced: no
    /// collection entry names them and nothing staged them for a collection.
    async fn unclaimed(&self, bytes: &[u8]) -> Hash {
        let held = self
            .storage
            .blobs
            .add_slice(bytes)
            .temp_tag()
            .await
            .unwrap();
        let hash = held.hash();
        drop(held);
        hash
    }

    /// Wait until a collect run has happened after this call.
    ///
    /// The marker is unreferenced, so the run that reclaims it has already
    /// consulted every protection the store's collections have. Waiting for it
    /// is how a test knows the moment it observes is after such a run.
    async fn wait_for_collect_run(&self) {
        let marker = self.unclaimed(b"a marker no collection names").await;
        self.wait_collected(&marker).await;
    }

    /// Wait until the store no longer holds `hash`.
    async fn wait_collected(&self, hash: &Hash) {
        let deadline = Instant::now() + WAIT;
        while self.holds(hash).await {
            assert!(
                Instant::now() < deadline,
                "{} was never collected",
                hash.to_hex()
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Wait until the store holds `hash`, and report how large it is.
    async fn wait_held(&self, hash: &Hash) -> u64 {
        let deadline = Instant::now() + WAIT;
        loop {
            if let Some(len) = self.bytes(&hash.to_hex()).await {
                return len;
            }
            assert!(
                Instant::now() < deadline,
                "{} was never held",
                hash.to_hex()
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Import bytes under `name` and return the document id.
    async fn import(
        &self,
        data_dir: &Path,
        namespace: NamespaceId,
        name: &str,
        bytes: &[u8],
    ) -> String {
        let path = write_file(data_dir, name, bytes);
        let outcome = self
            .storage
            .import_original(namespace, &path)
            .await
            .unwrap();
        assert!(!outcome.duplicate, "{name} was already a member");
        outcome.document.id
    }
}

/// Write `bytes` under `name` in the data directory.
fn write_file(data_dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    let path = data_dir.join(name);
    std::fs::write(&path, bytes).unwrap();
    path
}

/// A text extraction of `text` on `pages` pages, with one figure.
fn extraction(text: &str, pages: u32, figure: &[u8]) -> Extraction {
    Extraction {
        mime: "application/pdf".to_string(),
        text: text.to_string(),
        units: Some(UnitSet {
            kind: UnitKind::Page,
            total: pages,
        }),
        locations: vec![Location {
            number: 1,
            start: 0,
            end: text.len(),
            sheet: None,
        }],
        figures: vec![ExtractedFigure {
            bytes: figure.to_vec(),
            mime: "image/png".to_string(),
            unit: Some(1),
        }],
        diagnostics: Diagnostics::default(),
    }
}

/// An unreferenced blob is collected, and a document's original, evidence and
/// figure bytes are not: they belong to the collection, and trash keeps them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_bytes_survive_collecting_while_unclaimed_bytes_do_not() {
    let temp = tempfile::tempdir().unwrap();
    let store = Store::open(temp.path()).await;
    let (namespace, _) = store.storage.create_collection("Retained").await.unwrap();

    let original = b"the original file's bytes";
    let document_id = store
        .import(temp.path(), namespace, "original.bin", original)
        .await;
    let figure = b"a figure's encoded bytes";
    let committed = store
        .storage
        .commit_extraction(namespace, &document_id, extraction("hello", 1, figure))
        .await
        .unwrap();
    assert_eq!(committed, CommitOutcome::Written);

    let head = store
        .storage
        .document_head(namespace, &document_id)
        .await
        .unwrap()
        .unwrap();
    let evidence_hash = head.evidence().expect("the result is ready").to_string();
    let evidence = store
        .storage
        .evidence(namespace, &head)
        .await
        .unwrap()
        .expect("the evidence is local");
    let figure_hash = evidence.figures[0].blob.clone();

    // An unreferenced blob goes, which is what makes the run that kept the
    // others meaningful.
    store.wait_for_collect_run().await;

    assert_eq!(
        store.bytes(&Hash::new(original).to_hex()).await,
        Some(original.len() as u64),
        "an active document's original is the collection's"
    );
    assert!(
        store.bytes(&evidence_hash).await.is_some(),
        "an active document's evidence is the collection's"
    );
    assert!(
        store.bytes(&figure_hash).await.is_some(),
        "an active document's figure is the collection's"
    );

    // Trash hides a document; it never erases it.
    store
        .storage
        .trash_document(namespace, &document_id)
        .await
        .unwrap();
    store.wait_for_collect_run().await;

    assert_eq!(
        store.bytes(&Hash::new(original).to_hex()).await,
        Some(original.len() as u64),
        "a trashed document's original is still the collection's"
    );
    assert!(
        store.bytes(&evidence_hash).await.is_some(),
        "a trashed document's evidence is still the collection's"
    );
    assert!(
        store.bytes(&figure_hash).await.is_some(),
        "a trashed document's figure is still the collection's"
    );
}

/// Bytes two collections share survive deleting one of them and are freed once
/// the last collection that names them is gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_shared_original_outlives_one_collection_and_not_both() {
    let temp = tempfile::tempdir().unwrap();
    let store = Store::open(temp.path()).await;
    let (first, _) = store.storage.create_collection("First").await.unwrap();
    let (second, _) = store.storage.create_collection("Second").await.unwrap();

    let bytes = b"the same bytes in two independent collections";
    let hash = Hash::new(bytes);
    let first_document = store.import(temp.path(), first, "shared.bin", bytes).await;
    let second_document = store
        .import(temp.path(), second, "shared-again.bin", bytes)
        .await;
    assert_eq!(
        first_document, second_document,
        "identical bytes are one blob"
    );
    assert_eq!(store.wait_held(&hash).await, bytes.len() as u64);

    store.storage.delete_collection(first).await.unwrap();
    store.wait_for_collect_run().await;
    assert_eq!(
        store.bytes(&hash.to_hex()).await,
        Some(bytes.len() as u64),
        "the other collection still names these bytes"
    );

    store.storage.delete_collection(second).await.unwrap();
    store.wait_collected(&hash).await;
}

/// Bytes an interrupted publication staged are the collection's until the
/// collection is deleted, across a restart; deleting the collection frees them.
#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn staged_bytes_belong_to_the_collection_until_it_is_deleted() {
    let source_dir = tempfile::tempdir().unwrap();
    let reader_dir = tempfile::tempdir().unwrap();

    let source = Store::open(source_dir.path()).await;
    let (namespace, _) = source
        .storage
        .create_collection("Read only here")
        .await
        .unwrap();
    let ticket = {
        let doc = source
            .storage
            .docs()
            .open(namespace)
            .await
            .unwrap()
            .expect("the collection exists");
        let ticket = doc
            .share(ShareMode::Read, AddrInfoOptions::Id)
            .await
            .unwrap();
        doc.close().await.unwrap();
        ticket
    };

    // A read-only replica can store bytes for the collection but can never
    // publish the entry that names them, which is exactly an interrupted
    // publication: the bytes are local, and nothing in any collection refers
    // to them.
    let read_only = Store::open(reader_dir.path()).await;
    let imported = read_only
        .storage
        .register_collection_import(&ticket)
        .await
        .unwrap();
    assert_eq!(imported, namespace);

    let staged = b"bytes staged for a collection that cannot publish them";
    let hash = Hash::new(staged);
    let path = write_file(reader_dir.path(), "staged.bin", staged);
    let error = read_only
        .storage
        .import_original(namespace, &path)
        .await
        .expect_err("a read-only replica cannot publish membership");
    assert!(
        error.to_string().to_lowercase().contains("read"),
        "the failure is the replica's, not the store's: {error}"
    );
    assert_eq!(
        read_only.bytes(&hash.to_hex()).await,
        Some(staged.len() as u64),
        "the staged bytes are local"
    );
    assert!(
        read_only
            .storage
            .document_head(namespace, &hash.to_hex())
            .await
            .unwrap()
            .is_none(),
        "nothing published a membership for the staged bytes"
    );

    // Collecting does not touch them, and neither does a restart.
    read_only.wait_for_collect_run().await;
    assert_eq!(
        read_only.bytes(&hash.to_hex()).await,
        Some(staged.len() as u64),
        "staged bytes belong to the collection, not to the moment they were written"
    );

    read_only.storage.shutdown().await.unwrap();
    drop(read_only);

    let reopened = Store::open(reader_dir.path()).await;
    reopened.wait_for_collect_run().await;
    assert_eq!(
        reopened.bytes(&hash.to_hex()).await,
        Some(staged.len() as u64),
        "a restart does not forget what the collection staged"
    );

    reopened.storage.delete_collection(namespace).await.unwrap();
    reopened.wait_collected(&hash).await;
    assert!(
        !reopened.storage.collection_exists(namespace).await.unwrap(),
        "the collection is gone with its staged bytes"
    );

    source.storage.shutdown().await.unwrap();
}

/// A superseded record body is garbage: the entry that named it has been
/// replaced, so nothing can read it again, while the record the collection
/// currently holds is kept.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_superseded_record_body_is_collected_and_its_replacement_is_kept() {
    let temp = tempfile::tempdir().unwrap();
    let store = Store::open(temp.path()).await;
    let (namespace, _) = store.storage.create_collection("Records").await.unwrap();
    let document_id = store
        .import(temp.path(), namespace, "kept.bin", b"kept bytes")
        .await;

    let active = store
        .storage
        .document_head(namespace, &document_id)
        .await
        .unwrap()
        .unwrap();
    assert!(active.is_active());
    let previous: Hash = active.membership_revision.clone().unwrap().parse().unwrap();

    store
        .storage
        .trash_document(namespace, &document_id)
        .await
        .unwrap();
    let trashed = store
        .storage
        .document_head(namespace, &document_id)
        .await
        .unwrap()
        .unwrap();
    assert!(!trashed.is_active());
    let current: Hash = trashed
        .membership_revision
        .clone()
        .unwrap()
        .parse()
        .unwrap();
    assert_ne!(previous, current, "trash replaced the membership record");

    store.wait_collected(&previous).await;
    assert!(
        store.bytes(&current.to_hex()).await.is_some(),
        "the membership the collection records now is kept"
    );
}
