//! Two real peers over one iroh collection.
//!
//! Every test here builds two [`AppState`]s over separate temporary data
//! directories, each with its own iroh endpoint, blob store and search index,
//! and joins them with a real share ticket. What is asserted is what a caller
//! observes through the app's public operations: import outcomes, document
//! heads, the statuses a listing reports, the bytes of an original, the exact
//! passage a citation resolves to, and the bytes and media type of a figure.
//!
//! Sync tickets are reduced to their direct addresses before they are imported,
//! so the peers connect over loopback/LAN IP and never depend on a relay, a
//! discovery service or an event arriving in a particular order. Where a
//! missing blob is needed, it is staged through the public blob store and docs
//! entry interface — the same records the app writes — never through a
//! test-only production seam.

use std::future::Future;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use insight_core::research::DocumentStatus;
use insight_core::storage::{
    blob_key, doc_key, result_key, DocumentHead, DocumentRecord, Evidence, FigureRef, Membership,
    ResultRecord, ResultState,
};
use insight_core::{AppEvent, AppState, Config, Research};
use iroh_blobs::Hash;
use iroh_docs::{DocTicket, NamespaceId};
use tempfile::TempDir;
use tokio::sync::mpsc;

const UNICODE_PDF: &[u8] = include_bytes!("fixtures/unicode.pdf");
const NOTE_TXT: &[u8] = include_bytes!("fixtures/note.txt");

/// A bounded wait: long enough for local extraction and sync, short enough to
/// fail the test instead of hanging.
const WAIT: Duration = Duration::from_secs(60);

/// How often polling reads observable state.
const POLL: Duration = Duration::from_millis(25);

/// One whole app, with its own data directory and iroh endpoint.
struct Peer {
    temp: TempDir,
    state: AppState,
    _events: mpsc::UnboundedReceiver<AppEvent>,
}

impl Peer {
    async fn new() -> Self {
        Self::open(tempfile::tempdir().unwrap()).await
    }

    /// Open an app over an existing data directory.
    ///
    /// A directory the previous app released through [`AppState::shutdown`]
    /// opens immediately: the shutdown waited for every task holding the redb
    /// stores and the LMDB index, so there is nothing left to race.
    async fn open(temp: TempDir) -> Self {
        let config = Self::config(&temp);
        config.ensure_dirs().unwrap();
        let (state, events) = AppState::new(config.clone())
            .await
            .unwrap_or_else(|error| panic!("failed to open the app: {error:#}"));
        Self {
            temp,
            state,
            _events: events,
        }
    }

    fn config(temp: &TempDir) -> Config {
        Config {
            data_dir: temp.path().to_path_buf(),
            iroh_dir: temp.path().join("iroh"),
            search_dir: temp.path().join("search"),
            conversations_dir: temp.path().join("conversations"),
            settings_file: temp.path().join("settings.json"),
        }
    }

    fn research(&self) -> Research {
        self.state.research()
    }

    fn path(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.temp.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }

    async fn collection(&self, name: &str) -> NamespaceId {
        self.state
            .storage
            .write()
            .await
            .create_collection(name)
            .await
            .unwrap()
            .0
    }

    async fn share(&self, namespace: NamespaceId) -> DocTicket {
        let ticket = self
            .state
            .storage
            .read()
            .await
            .share_collection(namespace)
            .await
            .unwrap();
        ticket.parse().unwrap()
    }

    /// Import a collection ticket, reduced to its direct addresses.
    async fn join(&self, ticket: &DocTicket) -> NamespaceId {
        self.state
            .import_collection(&direct_only(ticket))
            .await
            .unwrap()
    }

    async fn head(&self, namespace: NamespaceId, document_id: &str) -> Option<DocumentHead> {
        self.state
            .storage
            .read()
            .await
            .document_head(namespace, document_id)
            .await
            .unwrap()
    }

    async fn original(&self, namespace: NamespaceId, document_id: &str) -> Option<Vec<u8>> {
        self.state
            .storage
            .read()
            .await
            .original(namespace, document_id)
            .await
            .unwrap()
    }

    async fn blob_available(&self, hash: &str) -> bool {
        self.state
            .storage
            .read()
            .await
            .blob_available(hash)
            .await
            .unwrap()
    }

    /// Store bytes in this peer's blob store and retain them, without making
    /// them visible to the collection yet.
    async fn stage_blob(&self, bytes: &[u8]) -> Hash {
        let storage = self.state.storage.read().await;
        let tag = storage.blobs.add_slice(bytes).await.unwrap();
        storage
            .blobs
            .tags()
            .set(tag.hash.to_string(), tag.hash_and_format())
            .await
            .unwrap();
        tag.hash
    }

    /// Write one entry into a collection with this peer's default author.
    async fn write_entry(&self, namespace: NamespaceId, key: String, hash: Hash, len: u64) {
        let storage = self.state.storage.read().await;
        let doc = storage.docs().open(namespace).await.unwrap().unwrap();
        doc.set_hash(storage.author_id(), key.into_bytes(), hash, len)
            .await
            .unwrap();
        doc.close().await.unwrap();
    }

    /// Publish a `blob/` entry for content this peer already has.
    async fn publish_blob(&self, namespace: NamespaceId, hash: Hash, len: u64) {
        self.write_entry(namespace, blob_key(&hash.to_hex()), hash, len)
            .await;
    }

    /// Stage one document's membership record, writing it exactly as an import
    /// does. The original's bytes are not stored and `blob/<id>` is not
    /// published unless the test does that separately.
    async fn stage_membership(
        &self,
        namespace: NamespaceId,
        document_id: &str,
        name: &str,
    ) -> DocumentRecord {
        let record = DocumentRecord {
            name: name.to_string(),
            imported_by: self.state.storage.read().await.author_id(),
            imported_at: "2024-01-01T00:00:00Z".to_string(),
            membership: Membership::Active,
        };
        let bytes = serde_json::to_vec(&record).unwrap();
        let hash = self.stage_blob(&bytes).await;
        self.write_entry(namespace, doc_key(document_id), hash, bytes.len() as u64)
            .await;
        // Membership makes the document visible; the original may still be
        // missing on this peer and is not published here.
        record
    }

    /// Stage a `result/` entry whose record content this peer does not have.
    ///
    /// Returns the record's content hash: the evidence revision the collection
    /// will report once the content arrives.
    async fn stage_result_without_content(
        &self,
        namespace: NamespaceId,
        document_id: &str,
        result: &ResultRecord,
    ) -> String {
        let bytes = serde_json::to_vec(result).unwrap();
        let hash = Hash::new(&bytes);
        self.write_entry(namespace, result_key(document_id), hash, bytes.len() as u64)
            .await;
        hash.to_hex()
    }

    /// Stop this app through its public shutdown and keep its data directory.
    ///
    /// [`AppState::shutdown`] stops the chat generations, the pipeline's
    /// watchers, recovery and workers, the search index writer, and then the
    /// endpoint, docs engine and blob store. When it returns, the directory
    /// holds exactly what a real restart would find.
    async fn stop(self) -> TempDir {
        let Peer {
            temp,
            state,
            _events,
        } = self;
        drop(_events);
        state.shutdown().await.unwrap();
        drop(state);
        temp
    }

    async fn close(self) {
        let temp = self.stop().await;
        drop(temp);
    }
}

/// Keep only IP addresses in a ticket, so a test connection cannot wait on a
/// relay or a discovery lookup.
fn direct_only(ticket: &DocTicket) -> String {
    let mut ticket = ticket.clone();
    for node in &mut ticket.nodes {
        node.addrs.retain(|addr| !addr.is_relay());
    }
    assert!(
        ticket.nodes.iter().any(|node| !node.addrs.is_empty()),
        "the share ticket carries no direct address; this environment cannot run a peer test"
    );
    ticket.to_string()
}

/// Poll `condition` until it holds, or fail with `what` after [`WAIT`].
async fn eventually<F, Fut>(what: &str, mut condition: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    let deadline = Instant::now() + WAIT;
    loop {
        if condition().await {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(POLL).await;
    }
}

/// Poll `read` until it yields a value, or fail with `what` after [`WAIT`].
async fn eventually_value<T, F, Fut>(what: &str, mut read: F) -> T
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Option<T>>,
{
    let deadline = Instant::now() + WAIT;
    loop {
        if let Some(value) = read().await {
            return value;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(POLL).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_peer_joining_one_ticket_receives_the_imported_note() {
    let a = Peer::new().await;
    let namespace = a.collection("Shared note").await;
    let ticket = a.share(namespace).await;

    let b = Peer::new().await;
    assert_eq!(b.join(&ticket).await, namespace);

    // The importer publishes a document after the peer joined: the entry and
    // its content travel over the live sync.
    let report = a
        .state
        .pipeline
        .import_files(namespace, vec![a.path("note.txt", NOTE_TXT)])
        .await;
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    let document_id = report.imported[0].document_id.clone();

    eventually("the joining peer to receive the original", || async {
        b.original(namespace, &document_id).await.as_deref() == Some(NOTE_TXT)
    })
    .await;

    let result = eventually_value("the importer's ready result", || async {
        match a
            .head(namespace, &document_id)
            .await
            .map(|head| head.result)
        {
            Some(ResultState::Ready { .. }) => a.head(namespace, &document_id).await,
            _ => None,
        }
    })
    .await;
    assert!(matches!(result.result, ResultState::Ready { .. }));

    let summary = eventually_value("the joining peer's ready document", || async {
        let summary = b
            .research()
            .document(namespace, &document_id)
            .await
            .unwrap()?;
        matches!(summary.status, DocumentStatus::Ready { .. }).then_some(summary)
    })
    .await;
    assert_eq!(summary.name.as_deref(), Some("note.txt"));

    a.close().await;
    b.close().await;
}

/// The evidence projection and blob hash `commit_extraction` derives from one
/// extraction, without storing it.
fn project(extraction: &insight_core::Extraction) -> (Evidence, Hash) {
    let figures = extraction
        .figures
        .iter()
        .map(|figure| FigureRef {
            blob: Hash::new(&figure.bytes).to_hex(),
            mime: figure.mime.clone(),
            unit: figure.unit,
        })
        .collect();
    let evidence = Evidence {
        text: extraction.text.clone(),
        units: extraction.units,
        locations: extraction.locations.clone(),
        figures,
        diagnostics: extraction.diagnostics.clone(),
    };
    let bytes = serde_json::to_vec(&evidence).unwrap();
    let hash = Hash::new(&bytes);
    (evidence, hash)
}

/// The `Ready` result record `commit_extraction` writes for one extraction.
fn ready_record(extraction: &insight_core::Extraction) -> (ResultRecord, Hash) {
    let (_, evidence_hash) = project(extraction);
    let record = ResultRecord::Ready {
        evidence: evidence_hash.to_hex(),
        mime: extraction.mime.clone(),
        units: extraction.units,
    };
    let bytes = serde_json::to_vec(&record).unwrap();
    (record, Hash::new(&bytes))
}

/// Wait until a peer's collection records a ready result for the document.
async fn wait_ready(peer: &Peer, namespace: NamespaceId, document_id: &str) -> DocumentHead {
    eventually_value("a ready extraction result", || async {
        match peer.head(namespace, document_id).await {
            Some(head) if matches!(head.result, ResultState::Ready { .. }) => Some(head),
            _ => None,
        }
    })
    .await
}

/// Wait until a peer holds the document's evidence bytes and can describe it.
async fn wait_outline(
    peer: &Peer,
    namespace: NamespaceId,
    document_id: &str,
) -> insight_core::DocumentOutline {
    eventually_value("the document's evidence", || async {
        peer.research().outline(namespace, document_id).await.ok()
    })
    .await
}

/// Wait until a peer holds the document's original bytes.
async fn wait_original(peer: &Peer, namespace: NamespaceId, document_id: &str, expected: &[u8]) {
    eventually("the document's original bytes", || async {
        peer.original(namespace, document_id).await.as_deref() == Some(expected)
    })
    .await;
}

/// Wait until a peer's status for the document is `expected`.
async fn wait_status(
    peer: &Peer,
    namespace: NamespaceId,
    document_id: &str,
    expected: DocumentStatus,
) {
    eventually(&format!("document status {expected:?}"), || async {
        peer.research()
            .document(namespace, document_id)
            .await
            .ok()
            .flatten()
            .is_some_and(|summary| summary.status == expected)
    })
    .await;
}

/// A small synthetic extraction with its own text and one figure.
fn synthetic(marker: &str, figure: &[u8], mime: &str) -> insight_core::Extraction {
    let text = format!("{marker}: only this run's text may be served.");
    let end = text.len();
    insight_core::Extraction {
        mime: "application/pdf".to_string(),
        text,
        units: Some(insight_core::UnitSet {
            kind: insight_core::UnitKind::Page,
            total: 1,
        }),
        locations: vec![insight_core::Location {
            number: 1,
            start: 0,
            end,
            sheet: None,
        }],
        figures: vec![insight_core::extraction::ExtractedFigure {
            bytes: figure.to_vec(),
            mime: mime.to_string(),
            unit: Some(1),
        }],
        diagnostics: Default::default(),
    }
}

/// Import on one peer, join on the other, then take the importer away.
///
/// The joining peer must open the byte-identical original, resolve a citation
/// to the same multi-byte passage and revision, read the same image occurrence
/// with its actual media type, and still answer a search — all offline, from
/// what sync actually delivered.
#[tokio::test(flavor = "multi_thread")]
async fn a_joining_peer_keeps_the_evidence_original_and_figure_after_the_importer_leaves() {
    let a = Peer::new().await;
    let namespace = a.collection("Field notes").await;
    let report = a
        .state
        .pipeline
        .import_files(namespace, vec![a.path("unicode.pdf", UNICODE_PDF)])
        .await;
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    let document_id = report.imported[0].document_id.clone();
    let a_head = wait_ready(&a, namespace, &document_id).await;
    let revision = a_head.revision().unwrap().to_string();
    assert!(matches!(
        a_head.result,
        ResultState::Ready { ref mime, units: Some(units), .. }
            if mime == "application/pdf" && units.total == 3
    ));

    let ticket = a.share(namespace).await;
    let b = Peer::new().await;
    assert_eq!(b.join(&ticket).await, namespace);

    let b_outline = wait_outline(&b, namespace, &document_id).await;
    assert_eq!(b_outline.revision, revision);
    assert_eq!(b_outline.name, "unicode.pdf");
    assert_eq!(b_outline.mime, "application/pdf");
    assert_eq!(
        b_outline.units.map(|units| units.total),
        Some(3),
        "the joining peer reports the importer's three pages"
    );
    assert_eq!(b_outline.locations.len(), 3);
    assert_eq!(b_outline.figures.len(), 2);
    assert_eq!(b_outline.figures[0].mime, "image/jpeg");
    assert_eq!(b_outline.figures[0].unit, Some(1));
    assert_eq!(b_outline.figures[1].unit, Some(2));
    assert_eq!(
        b_outline.diagnostics.method,
        Some(insight_core::Method::Native)
    );
    wait_original(&b, namespace, &document_id, UNICODE_PDF).await;

    // The exact multi-byte passage is citable at the importer's revision, and
    // the page label comes from the extractor's range, not an ordinal guess.
    let phrase = "le coût total est 1 250 euros";
    let found = b
        .research()
        .find(namespace, &document_id, phrase, 5, 0)
        .await
        .unwrap();
    assert_eq!(found.len(), 1, "{found:?}");
    let citation = found[0].citation.clone();
    assert_eq!(found[0].quote(), phrase);
    assert_eq!(citation.revision, revision);
    assert_eq!(citation.collection_id, namespace.to_string());
    assert_eq!(citation.document_id, document_id);
    assert_eq!(
        found[0].labels,
        vec![insight_core::UnitLabel {
            number: 3,
            sheet: None
        }],
        "the repeated sentence is on every page; this phrase is only on page 3"
    );
    let opened = b
        .research()
        .citation(namespace, &citation, 40)
        .await
        .unwrap();
    assert_eq!(opened.quote(), phrase);
    assert_eq!(opened.citation.revision, revision);
    assert_eq!(opened.labels, found[0].labels);

    // Both occurrences carry the source's encoded JPEG, and occurrence 1 is on
    // page 2 even though its bytes equal occurrence 0's.
    let first = b
        .research()
        .figure(namespace, &document_id, &revision, 0)
        .await
        .unwrap();
    let second = b
        .research()
        .figure(namespace, &document_id, &revision, 1)
        .await
        .unwrap();
    assert_eq!(first.mime, "image/jpeg");
    assert_eq!(second.mime, "image/jpeg");
    assert_eq!(first.unit, Some(1));
    assert_eq!(second.unit, Some(2));
    assert_eq!(first.bytes, second.bytes);
    assert!(
        UNICODE_PDF
            .windows(first.bytes.len())
            .any(|window| window == first.bytes),
        "the figure is the source's encoded image"
    );

    // The joining peer built its index from the synced evidence, with no local
    // extraction; the hit is served against the same revision.
    eventually("the joining peer's search index", || async {
        b.research()
            .search(namespace, "figures", 10)
            .await
            .map(|response| !response.hits.is_empty())
            .unwrap_or_default()
    })
    .await;
    let hits = b.research().search(namespace, "figures", 10).await.unwrap();
    let hit = hits
        .hits
        .iter()
        .find(|hit| hit.document_id == document_id)
        .unwrap_or_else(|| panic!("the document is not in the hits: {hits:?}"));
    assert_eq!(hit.revision, revision);
    assert_eq!(
        hit.passage.quote().to_lowercase(),
        "figures",
        "the hit quotes the exact matched text"
    );
    let quoted = hit.quote.clone().expect("a body hit has a body quote");
    assert_eq!(quoted.revision, revision);
    let quote_passage = b.research().citation(namespace, &quoted, 20).await.unwrap();
    assert_eq!(quote_passage.quote().to_lowercase(), "figures");

    // Take the importer and its data away. Everything above must still hold.
    a.close().await;
    eventually("the importer to disconnect", || async {
        b.state
            .storage
            .read()
            .await
            .collection_sharing_status(namespace)
            .await
            .unwrap()
            .connected_peers
            == 0
    })
    .await;

    assert_eq!(
        b.original(namespace, &document_id).await.as_deref(),
        Some(UNICODE_PDF),
        "the original is byte-identical after the importer is gone"
    );
    assert_eq!(
        b.state
            .storage
            .read()
            .await
            .original_len(namespace, &document_id)
            .await
            .unwrap(),
        Some(UNICODE_PDF.len() as u64)
    );
    let offline = b
        .research()
        .citation(namespace, &citation, 40)
        .await
        .unwrap();
    assert_eq!(offline.quote(), phrase);
    assert_eq!(offline.citation.revision, revision);
    assert_eq!(offline.labels, found[0].labels);
    let offline_figure = b
        .research()
        .figure(namespace, &document_id, &revision, 1)
        .await
        .unwrap();
    assert_eq!(offline_figure.mime, "image/jpeg");
    assert_eq!(offline_figure.unit, Some(2));
    assert_eq!(offline_figure.bytes, second.bytes);
    let offline_hits = b.research().search(namespace, "figures", 10).await.unwrap();
    assert!(
        offline_hits
            .hits
            .iter()
            .any(|hit| hit.document_id == document_id && hit.revision == revision),
        "search still answers from the local index and storage: {offline_hits:?}"
    );

    b.close().await;
}

/// Keys can arrive before their content, at every level of a document.
///
/// The collection record, the original, the result record, the evidence and the
/// figures are published here in that order with their content deliberately
/// withheld, so the joining peer's statuses can be observed deterministically:
/// waiting for a record, pending, waiting for evidence, and readable. Content
/// then arrives over real iroh transfers from the other peer.
#[tokio::test(flavor = "multi_thread")]
async fn metadata_arriving_before_content_is_reported_as_waiting_then_becomes_readable() {
    let extraction = insight_core::extraction::extract(UNICODE_PDF.to_vec(), "unicode.pdf")
        .await
        .unwrap();
    let (evidence, evidence_hash) = project(&extraction);
    let evidence_bytes = serde_json::to_vec(&evidence).unwrap();
    let (result, result_hash) = ready_record(&extraction);
    let result_bytes = serde_json::to_vec(&result).unwrap();
    assert_eq!(Hash::new(&result_bytes), result_hash);
    let original_hash = Hash::new(UNICODE_PDF);
    let document_id = original_hash.to_hex();

    let a = Peer::new().await;
    let namespace = a.collection("Staged evidence").await;
    a.stage_membership(namespace, &document_id, "unicode.pdf")
        .await;

    let ticket = a.share(namespace).await;
    let b = Peer::new().await;
    assert_eq!(b.join(&ticket).await, namespace);

    // Membership content arrives; there is no result and no original yet. The
    // listing says so honestly instead of inventing text or a failure.
    eventually("the joining peer to read the membership record", || async {
        b.head(namespace, &document_id)
            .await
            .is_some_and(|head| head.record.is_some())
    })
    .await;
    assert_eq!(b.original(namespace, &document_id).await, None);
    assert!(!b.blob_available(&document_id).await);
    let pending = b
        .research()
        .document(namespace, &document_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(pending.name.as_deref(), Some("unicode.pdf"));
    assert_eq!(pending.status, DocumentStatus::Pending);
    assert!(b
        .research()
        .read(namespace, &document_id, None, 0, 100)
        .await
        .is_err());

    // The original's content arrives: a real blob transfer, not a local copy of
    // the fixture.
    assert_eq!(a.stage_blob(UNICODE_PDF).await, original_hash);
    a.publish_blob(namespace, original_hash, UNICODE_PDF.len() as u64)
        .await;
    wait_original(&b, namespace, &document_id, UNICODE_PDF).await;

    // The result record's key precedes its content.
    a.stage_result_without_content(namespace, &document_id, &result)
        .await;
    eventually("the result entry to arrive without its content", || async {
        b.head(namespace, &document_id)
            .await
            .is_some_and(|head| matches!(head.result, ResultState::Unknown { .. }))
    })
    .await;
    wait_status(
        &b,
        namespace,
        &document_id,
        DocumentStatus::WaitingForContent,
    )
    .await;
    assert!(matches!(
        b.research()
            .read(namespace, &document_id, None, 0, 100)
            .await
            .unwrap_err(),
        insight_core::ResearchError::WaitingForContent { .. }
    ));

    // The result record's content arrives; its evidence blob is still absent.
    assert_eq!(a.stage_blob(&result_bytes).await, result_hash);
    a.publish_blob(namespace, result_hash, result_bytes.len() as u64)
        .await;
    let b_head = wait_ready(&b, namespace, &document_id).await;
    assert_eq!(b_head.revision(), Some(result_hash.to_hex().as_str()));
    wait_status(
        &b,
        namespace,
        &document_id,
        DocumentStatus::WaitingForEvidence,
    )
    .await;
    assert!(matches!(
        b.research()
            .read(namespace, &document_id, None, 0, 100)
            .await
            .unwrap_err(),
        insight_core::ResearchError::WaitingForContent { .. }
    ));
    assert!(matches!(
        b.research()
            .figure(namespace, &document_id, &result_hash.to_hex(), 0)
            .await
            .unwrap_err(),
        insight_core::ResearchError::WaitingForContent { .. }
    ));

    // Figure bytes and then evidence bytes arrive. Both are separate
    // transfers; the evidence names the figure hashes, so the reader waits for
    // them independently.
    for figure in &extraction.figures {
        let hash = a.stage_blob(&figure.bytes).await;
        a.publish_blob(namespace, hash, figure.bytes.len() as u64)
            .await;
    }
    assert_eq!(a.stage_blob(&evidence_bytes).await, evidence_hash);
    a.publish_blob(namespace, evidence_hash, evidence_bytes.len() as u64)
        .await;

    let outline = wait_outline(&b, namespace, &document_id).await;
    let revision = result_hash.to_hex();
    assert_eq!(outline.revision, revision);
    assert_eq!(outline.text_bytes, extraction.text.len());
    assert_eq!(outline.locations, extraction.locations);
    assert_eq!(outline.figures.len(), 2);
    assert_eq!(outline.figures[0].unit, Some(1));
    assert_eq!(outline.figures[1].unit, Some(2));

    let figure = eventually_value("the first figure's bytes", || async {
        b.research()
            .figure(namespace, &document_id, &revision, 0)
            .await
            .ok()
    })
    .await;
    assert_eq!(figure.mime, "image/jpeg");
    assert_eq!(figure.unit, Some(1));
    assert_eq!(figure.bytes, extraction.figures[0].bytes);
    let second = b
        .research()
        .figure(namespace, &document_id, &revision, 1)
        .await
        .unwrap();
    assert_eq!(second.mime, "image/jpeg");
    assert_eq!(second.unit, Some(2));
    assert_eq!(second.bytes, extraction.figures[1].bytes);

    // The complete stored text arrived verbatim, and its multi-byte passage is
    // citable at the revision the result record names.
    let passage = b
        .research()
        .read(namespace, &document_id, Some(&revision), 0, 32 * 1024)
        .await
        .unwrap();
    assert_eq!(passage.text(), extraction.text);
    let phrase = "le coût total est 1 250 euros";
    let found = b
        .research()
        .find(namespace, &document_id, phrase, 1, 0)
        .await
        .unwrap();
    assert_eq!(found[0].quote(), phrase);
    assert_eq!(
        found[0].labels,
        vec![insight_core::UnitLabel {
            number: 3,
            sheet: None
        }]
    );
    assert_eq!(found[0].citation.revision, revision);
    assert_eq!(
        b.original(namespace, &document_id).await.as_deref(),
        Some(UNICODE_PDF)
    );

    a.close().await;
    b.close().await;
}

/// Both peers import the same bytes at the same time under different names.
///
/// Identical bytes are one member: the collection converges on one membership
/// record, both extractions leave one complete result, and a later import of
/// the same bytes reports the member without renaming it.
#[tokio::test(flavor = "multi_thread")]
async fn simultaneous_imports_of_the_same_bytes_converge_on_one_member() {
    let a = Peer::new().await;
    let namespace = a.collection("Simultaneous").await;
    let ticket = a.share(namespace).await;
    let b = Peer::new().await;
    assert_eq!(b.join(&ticket).await, namespace);
    eventually("the joining peer's collection metadata", || async {
        b.state
            .storage
            .read()
            .await
            .get_collection_metadata(namespace)
            .await
            .unwrap()
            .is_some()
    })
    .await;

    let a_path = a.path("report.pdf", UNICODE_PDF);
    let b_path = b.path("annex.pdf", UNICODE_PDF);
    let (from_a, from_b) = tokio::join!(
        a.state.pipeline.import_files(namespace, vec![a_path]),
        b.state.pipeline.import_files(namespace, vec![b_path]),
    );
    assert!(from_a.failed.is_empty(), "{:?}", from_a.failed);
    assert!(from_b.failed.is_empty(), "{:?}", from_b.failed);
    let document_id = from_a.imported[0].document_id.clone();
    assert_eq!(
        from_b.imported[0].document_id, document_id,
        "the same bytes are the same document id"
    );

    // One membership record wins on both peers, and it is one of the names the
    // imports actually used.
    let name = eventually_value("one converged membership record", || async {
        let a_head = a.head(namespace, &document_id).await?;
        let b_head = b.head(namespace, &document_id).await?;
        let a_name = a_head.record?.name;
        let b_name = b_head.record?.name;
        (a_name == b_name).then_some(a_name)
    })
    .await;
    assert!(
        ["report.pdf", "annex.pdf"].contains(&name.as_str()),
        "the member keeps an imported name, got {name}"
    );

    // Both peers extract the same bytes; the effective result is one complete
    // outcome with the same revision on both.
    let a_revision = wait_ready(&a, namespace, &document_id)
        .await
        .revision()
        .unwrap()
        .to_string();
    let b_revision = wait_ready(&b, namespace, &document_id)
        .await
        .revision()
        .unwrap()
        .to_string();
    let revision = eventually_value("one converged result revision", || async {
        let a_head = a.head(namespace, &document_id).await?;
        let b_head = b.head(namespace, &document_id).await?;
        let a_revision = a_head.revision()?.to_string();
        let b_revision = b_head.revision()?.to_string();
        (a_revision == b_revision).then_some(a_revision)
    })
    .await;
    assert_eq!(a_revision, revision);
    assert_eq!(b_revision, revision);

    let importer_outline = a.research().outline(namespace, &document_id).await.unwrap();
    for peer in [&a, &b] {
        let outline = wait_outline(peer, namespace, &document_id).await;
        assert_eq!(outline.revision, revision);
        assert_eq!(outline.name, name);
        assert_eq!(outline.locations, importer_outline.locations);
        assert_eq!(outline.text_bytes, importer_outline.text_bytes);
        let phrase = "le coût total est 1 250 euros";
        let found = peer
            .research()
            .find(namespace, &document_id, phrase, 1, 0)
            .await
            .unwrap();
        assert_eq!(found[0].quote(), phrase);
    }

    eventually("one member on both peers", || async {
        let a_page = a
            .research()
            .documents(namespace, false, 0, 10)
            .await
            .unwrap();
        let b_page = b
            .research()
            .documents(namespace, false, 0, 10)
            .await
            .unwrap();
        a_page.total == 1 && b_page.total == 1 && a_page.documents[0].id == document_id
    })
    .await;

    // A later import of the same bytes under a third name is a duplicate: it
    // reports the member and changes neither its name nor its result.
    let duplicate = b
        .state
        .pipeline
        .import_files(namespace, vec![b.path("renamed.pdf", UNICODE_PDF)])
        .await;
    assert!(duplicate.failed.is_empty(), "{:?}", duplicate.failed);
    assert!(duplicate.imported[0].duplicate);
    assert_eq!(duplicate.imported[0].document_id, document_id);
    assert_eq!(
        b.head(namespace, &document_id)
            .await
            .unwrap()
            .record
            .unwrap()
            .name,
        name,
        "a duplicate import does not rename the member"
    );
    assert_eq!(
        b.head(namespace, &document_id).await.unwrap().revision(),
        Some(revision.as_str())
    );
    eventually("the duplicate not to add a member", || async {
        let page = b
            .research()
            .documents(namespace, false, 0, 10)
            .await
            .unwrap();
        page.total == 1 && page.documents[0].name.as_deref() == Some(name.as_str())
    })
    .await;

    a.close().await;
    b.close().await;
}

/// Two peers complete the same document concurrently with different outcomes.
///
/// The collection keeps one effective `result/` entry. Whichever run wins, the
/// text, the mime, the location and the figure bytes a reader receives all come
/// from that run; the losing revision is explicitly stale, never applied to the
/// winning evidence.
#[tokio::test(flavor = "multi_thread")]
async fn concurrent_completions_select_one_complete_outcome_and_never_mix_runs() {
    let run_a = synthetic("Run A", b"\x89PNG\r\n\x1a\nrun-a", "image/png");
    let run_b = synthetic("Run B", b"\xff\xd8\xffrun-b", "image/jpeg");
    let (_, a_result_hash) = ready_record(&run_a);
    let (_, b_result_hash) = ready_record(&run_b);
    assert_ne!(a_result_hash, b_result_hash);

    let a = Peer::new().await;
    let namespace = a.collection("Two writers").await;

    // Membership only on the importer: the pipeline must not race the two
    // explicit completions below.
    let imported = a
        .state
        .storage
        .read()
        .await
        .import_original(namespace, &a.path("report.pdf", UNICODE_PDF))
        .await
        .unwrap();
    let document_id = imported.document.id.clone();
    assert!(!imported.duplicate);

    let ticket = a.share(namespace).await;
    let b = Peer::new().await;
    assert_eq!(b.join(&ticket).await, namespace);
    wait_original(&b, namespace, &document_id, UNICODE_PDF).await;

    let outcome_a = {
        let storage = a.state.storage.read().await;
        storage
            .commit_extraction(namespace, &document_id, run_a.clone())
            .await
            .unwrap()
    };
    let outcome_b = {
        let storage = b.state.storage.read().await;
        storage
            .commit_extraction(namespace, &document_id, run_b.clone())
            .await
            .unwrap()
    };
    assert_eq!(outcome_a, insight_core::storage::CommitOutcome::Written);
    assert_eq!(outcome_b, insight_core::storage::CommitOutcome::Written);

    let winning = eventually_value("one effective result record", || async {
        let a_head = a.head(namespace, &document_id).await?;
        let b_head = b.head(namespace, &document_id).await?;
        let a_revision = a_head.revision()?.to_string();
        let b_revision = b_head.revision()?.to_string();
        (a_revision == b_revision).then_some(a_revision)
    })
    .await;
    let expected_a = a_result_hash.to_hex();
    let expected_b = b_result_hash.to_hex();
    assert!(
        winning == expected_a || winning == expected_b,
        "the effective result is one of the two complete runs, got {winning}"
    );
    let (winner, loser) = if winning == expected_a {
        (&run_a, expected_b)
    } else {
        (&run_b, expected_a)
    };

    for peer in [&a, &b] {
        // The winning text and the winning figure are both served.
        let passage = eventually_value("the winning evidence", || async {
            peer.research()
                .read(namespace, &document_id, Some(&winning), 0, 4096)
                .await
                .ok()
        })
        .await;
        assert_eq!(passage.text(), winner.text);
        assert_eq!(passage.citation.revision, winning);
        assert_eq!(passage.labels.len(), 1);
        assert_eq!(passage.labels[0].number, 1);

        let figure = eventually_value("the winning figure", || async {
            peer.research()
                .figure(namespace, &document_id, &winning, 0)
                .await
                .ok()
        })
        .await;
        assert_eq!(figure.bytes, winner.figures[0].bytes);
        assert_eq!(figure.mime, winner.figures[0].mime);
        assert_eq!(figure.unit, winner.figures[0].unit);
        assert_eq!(
            figure.bytes.starts_with(b"\x89PNG"),
            figure.mime == "image/png",
            "the served bytes and media type are from the same run: {figure:?}"
        );

        // The listing's mime is the winner's, not the loser's.
        let summary = peer
            .research()
            .document(namespace, &document_id)
            .await
            .unwrap()
            .unwrap();
        let DocumentStatus::Ready { mime, .. } = summary.status else {
            panic!("the winning result is ready: {:?}", summary.status);
        };
        assert_eq!(mime, winner.mime);

        // The losing revision cannot be applied to the winning evidence.
        let stale = peer
            .research()
            .read(namespace, &document_id, Some(&loser), 0, 4096)
            .await
            .unwrap_err();
        assert!(
            matches!(stale, insight_core::ResearchError::StaleRevision { .. }),
            "a losing revision is stale, got {stale:?}"
        );
        let stale_figure = peer
            .research()
            .figure(namespace, &document_id, &loser, 0)
            .await
            .unwrap_err();
        assert!(matches!(
            stale_figure,
            insight_core::ResearchError::StaleRevision { .. }
        ));
        let stale_citation = insight_core::Citation {
            collection_id: namespace.to_string(),
            document_id: document_id.clone(),
            document_name: "report.pdf".to_string(),
            revision: loser.clone(),
            start_byte: 0,
            end_byte: 5,
        };
        let stale_open = peer
            .research()
            .citation(namespace, &stale_citation, 10)
            .await
            .unwrap_err();
        assert!(matches!(
            stale_open,
            insight_core::ResearchError::StaleRevision { .. }
        ));

        // The original is untouched by either extraction run.
        assert_eq!(
            peer.original(namespace, &document_id).await.as_deref(),
            Some(UNICODE_PDF)
        );
    }

    a.close().await;
    b.close().await;
}

/// Trash on one peer and restore on the other.
///
/// Trash hides the document, its passage and its figure on both peers
/// immediately. Restore on the other peer exposes the same result revision and
/// the same evidence; nothing is extracted again.
#[tokio::test(flavor = "multi_thread")]
async fn trash_on_one_peer_and_restore_on_the_other_converge_without_a_new_result() {
    let a = Peer::new().await;
    let namespace = a.collection("Reversible").await;
    let report = a
        .state
        .pipeline
        .import_files(namespace, vec![a.path("unicode.pdf", UNICODE_PDF)])
        .await;
    let document_id = report.imported[0].document_id.clone();
    let before = wait_ready(&a, namespace, &document_id).await;
    let revision = before.revision().unwrap().to_string();

    let ticket = a.share(namespace).await;
    let b = Peer::new().await;
    assert_eq!(b.join(&ticket).await, namespace);
    wait_outline(&b, namespace, &document_id).await;
    wait_original(&b, namespace, &document_id, UNICODE_PDF).await;

    b.state
        .pipeline
        .trash_document(namespace, &document_id)
        .await
        .unwrap();
    eventually("both peers to see the trashed membership", || async {
        a.head(namespace, &document_id)
            .await
            .is_some_and(|head| !head.is_active())
            && b.head(namespace, &document_id)
                .await
                .is_some_and(|head| !head.is_active())
    })
    .await;

    for peer in [&a, &b] {
        let page = peer
            .research()
            .documents(namespace, false, 0, 10)
            .await
            .unwrap();
        assert_eq!(page.total, 0, "a trashed document is not listed");
        let trashed = peer
            .research()
            .documents(namespace, true, 0, 10)
            .await
            .unwrap();
        assert_eq!(trashed.total, 1);
        assert!(!trashed.documents[0].is_active());
        assert!(matches!(
            peer.research()
                .read(namespace, &document_id, Some(&revision), 0, 100)
                .await
                .unwrap_err(),
            insight_core::ResearchError::NotFound { .. }
        ));
        assert!(
            matches!(
                peer.research()
                    .figure(namespace, &document_id, &revision, 0)
                    .await
                    .unwrap_err(),
                insight_core::ResearchError::NotFound { .. }
            ),
            "a trashed document's figure is not exposed"
        );
        assert_eq!(
            peer.head(namespace, &document_id).await.unwrap().revision(),
            Some(revision.as_str()),
            "trash did not touch the result"
        );
    }

    a.state
        .pipeline
        .restore_document(namespace, &document_id)
        .await
        .unwrap();
    eventually("both peers to see the restored membership", || async {
        a.head(namespace, &document_id)
            .await
            .is_some_and(|head| head.is_active())
            && b.head(namespace, &document_id)
                .await
                .is_some_and(|head| head.is_active())
    })
    .await;

    for peer in [&a, &b] {
        let head = peer.head(namespace, &document_id).await.unwrap();
        assert_eq!(
            head.result, before.result,
            "restore exposes the same result, without extracting again"
        );
        assert_eq!(head.revision(), Some(revision.as_str()));
        let outline = peer
            .research()
            .outline(namespace, &document_id)
            .await
            .unwrap();
        assert_eq!(outline.revision, revision);
        let phrase = "le coût total est 1 250 euros";
        let found = peer
            .research()
            .find(namespace, &document_id, phrase, 1, 0)
            .await
            .unwrap();
        assert_eq!(found[0].quote(), phrase);
        assert_eq!(found[0].citation.revision, revision);
        let figure = peer
            .research()
            .figure(namespace, &document_id, &revision, 1)
            .await
            .unwrap();
        assert_eq!(figure.mime, "image/jpeg");
        assert_eq!(figure.unit, Some(2));
        assert_eq!(
            peer.research()
                .documents(namespace, false, 0, 10)
                .await
                .unwrap()
                .total,
            1
        );
    }

    a.close().await;
    b.close().await;
}

/// The state after a peer is stopped with a result record it cannot back with
/// evidence bytes: every key is known, the evidence and figure content is not.
struct InterruptedDownload {
    importer: Peer,
    stopped: Option<TempDir>,
    namespace: NamespaceId,
    ticket: DocTicket,
    document_id: String,
    revision: String,
    evidence_hash: Hash,
    evidence_bytes: Vec<u8>,
    extraction: insight_core::Extraction,
}

/// Build a deterministic interrupted evidence download.
///
/// The importer publishes the document's keys first — membership, original,
/// result record, then `blob/` entries for the evidence and figures whose
/// content it does not have yet. The joining peer therefore knows the complete
/// result and waits for content. The joining peer is then stopped before the
/// importer gains that content; [`InterruptedDownload::publish_missing_content`]
/// is what finally gives it the bytes, with no entry to rewrite.
async fn interrupted_evidence_download() -> InterruptedDownload {
    let extraction = insight_core::extraction::extract(UNICODE_PDF.to_vec(), "unicode.pdf")
        .await
        .unwrap();
    let (evidence_record, evidence_hash) = project(&extraction);
    let evidence = serde_json::to_vec(&evidence_record).unwrap();
    let (result, result_hash) = ready_record(&extraction);
    let result_bytes = serde_json::to_vec(&result).unwrap();
    let original_hash = Hash::new(UNICODE_PDF);
    let document_id = original_hash.to_hex();
    let revision = result_hash.to_hex();

    let importer = Peer::new().await;
    let namespace = importer.collection("Interrupted download").await;
    importer
        .stage_membership(namespace, &document_id, "unicode.pdf")
        .await;
    // The original is complete at the importer, so the joining peer's fetch of
    // it is a normal transfer.
    assert_eq!(importer.stage_blob(UNICODE_PDF).await, original_hash);
    importer
        .publish_blob(namespace, original_hash, UNICODE_PDF.len() as u64)
        .await;

    // The result record is complete at the importer; the evidence and figure
    // blob entries are published while their content is still missing.
    assert_eq!(importer.stage_blob(&result_bytes).await, result_hash);
    importer
        .publish_blob(namespace, result_hash, result_bytes.len() as u64)
        .await;
    importer
        .write_entry(
            namespace,
            result_key(&document_id),
            result_hash,
            result_bytes.len() as u64,
        )
        .await;
    importer
        .write_entry(
            namespace,
            blob_key(&evidence_hash.to_hex()),
            evidence_hash,
            evidence.len() as u64,
        )
        .await;
    for figure in &extraction.figures {
        let hash = Hash::new(&figure.bytes);
        importer
            .write_entry(
                namespace,
                blob_key(&hash.to_hex()),
                hash,
                figure.bytes.len() as u64,
            )
            .await;
    }

    let ticket = importer.share(namespace).await;
    let joining = Peer::new().await;
    assert_eq!(joining.join(&ticket).await, namespace);
    wait_original(&joining, namespace, &document_id, UNICODE_PDF).await;
    wait_ready(&joining, namespace, &document_id).await;
    wait_status(
        &joining,
        namespace,
        &document_id,
        DocumentStatus::WaitingForEvidence,
    )
    .await;
    assert!(matches!(
        joining
            .research()
            .read(namespace, &document_id, Some(&revision), 0, 4096)
            .await
            .unwrap_err(),
        insight_core::ResearchError::WaitingForContent { .. }
    ));

    let stopped = joining.stop().await;

    InterruptedDownload {
        importer,
        stopped: Some(stopped),
        namespace,
        ticket,
        document_id,
        revision,
        evidence_hash,
        evidence_bytes: evidence,
        extraction,
    }
}

impl InterruptedDownload {
    /// The stopped peer's data directory, to open an app over it.
    fn data_dir(&mut self) -> TempDir {
        self.stopped
            .take()
            .expect("the interrupted peer's directory was already reopened")
    }

    /// Give the importer the content its published entries already name.
    ///
    /// No entry changes: the evidence and figure blobs were published by the
    /// importer before it held their bytes, so the recovered state is exactly
    /// "the keys were known, the content was not". The importer's `blob/`
    /// entries name the hashes, so a peer that asks for them gets them.
    async fn publish_missing_content(&self) {
        assert_eq!(
            self.importer.stage_blob(&self.evidence_bytes).await,
            self.evidence_hash
        );
        for figure in &self.extraction.figures {
            assert_eq!(
                self.importer.stage_blob(&figure.bytes).await,
                Hash::new(&figure.bytes)
            );
        }
    }
}

/// Reopening after an interrupted download reports an honest wait, not empty
/// text, zero pages or an extraction failure.
#[tokio::test(flavor = "multi_thread")]
async fn an_interrupted_download_reopens_as_an_honest_wait() {
    let mut interrupted = interrupted_evidence_download().await;
    let opened = Peer::open(interrupted.data_dir()).await;
    opened.state.restore_configs_from_settings().await.unwrap();

    let head = opened
        .head(interrupted.namespace, &interrupted.document_id)
        .await
        .expect("the reopened peer still records the document");
    assert!(
        head.record.is_some(),
        "the membership record's content survived the restart"
    );
    assert!(
        matches!(head.result, ResultState::Ready { .. }),
        "the result record's content survived the restart: {:?}",
        head.result
    );
    let summary = opened
        .research()
        .document(interrupted.namespace, &interrupted.document_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        summary.status,
        DocumentStatus::WaitingForEvidence,
        "the known result's evidence has not arrived"
    );
    assert_eq!(
        opened
            .head(interrupted.namespace, &interrupted.document_id)
            .await
            .unwrap()
            .revision(),
        Some(interrupted.revision.as_str())
    );
    assert!(matches!(
        opened
            .research()
            .read(
                interrupted.namespace,
                &interrupted.document_id,
                None,
                0,
                100
            )
            .await
            .unwrap_err(),
        insight_core::ResearchError::WaitingForContent { .. }
    ));
    assert!(matches!(
        opened
            .research()
            .figure(
                interrupted.namespace,
                &interrupted.document_id,
                &interrupted.revision,
                0
            )
            .await
            .unwrap_err(),
        insight_core::ResearchError::WaitingForContent { .. }
    ));
    assert_eq!(
        opened
            .original(interrupted.namespace, &interrupted.document_id)
            .await
            .as_deref(),
        Some(UNICODE_PDF)
    );
    assert!(
        !opened
            .blob_available(&interrupted.evidence_hash.to_hex())
            .await,
        "the reopened peer has not invented the missing evidence"
    );

    // The importer gains the content its entries already named, and the
    // reopened peer connects to it again. No entry is rewritten: the content
    // arrives because the reopened peer asks for the blobs the collection names
    // and it does not hold.
    interrupted.publish_missing_content().await;
    opened
        .state
        .import_collection(&direct_only(&interrupted.ticket))
        .await
        .unwrap();
    eventually("the reopened peer to reconnect to the importer", || async {
        opened
            .state
            .storage
            .read()
            .await
            .collection_sharing_status(interrupted.namespace)
            .await
            .unwrap()
            .connected_peers
            > 0
    })
    .await;

    let outline = wait_outline(&opened, interrupted.namespace, &interrupted.document_id).await;
    assert_eq!(outline.revision, interrupted.revision);
    assert_eq!(outline.text_bytes, interrupted.extraction.text.len());
    let figure = eventually_value("the figure after the reconnect", || async {
        opened
            .research()
            .figure(
                interrupted.namespace,
                &interrupted.document_id,
                &interrupted.revision,
                1,
            )
            .await
            .ok()
    })
    .await;
    assert_eq!(figure.bytes, interrupted.extraction.figures[1].bytes);
    assert_eq!(figure.mime, "image/jpeg");

    opened.close().await;
    interrupted.importer.close().await;
}

/// A reopened peer finishes the download the interruption left incomplete.
///
/// The importer published the evidence and figure entries and, by now, holds
/// their bytes; the joining peer has the keys only. Reopening reconciles the
/// collection against local state, so the missing content must be asked for and
/// fetched, and the document must become readable and searchable — from the
/// collection's keys alone, with nothing rewritten at the importer.
#[tokio::test(flavor = "multi_thread")]
async fn a_reopened_peer_finishes_an_interrupted_evidence_download() {
    let mut interrupted = interrupted_evidence_download().await;
    interrupted.publish_missing_content().await;
    let opened = Peer::open(interrupted.data_dir()).await;
    opened.state.restore_configs_from_settings().await.unwrap();
    // Re-importing the same ticket is idempotent and gives the reopened peer a
    // direct route to the importer, so this test is about content recovery and
    // not about address discovery.
    opened.join(&interrupted.ticket).await;
    eventually("the reopened peer to reconnect to the importer", || async {
        opened
            .state
            .storage
            .read()
            .await
            .collection_sharing_status(interrupted.namespace)
            .await
            .unwrap()
            .connected_peers
            > 0
    })
    .await;

    let outline = wait_outline(&opened, interrupted.namespace, &interrupted.document_id).await;
    assert_eq!(outline.revision, interrupted.revision);
    assert_eq!(outline.text_bytes, interrupted.extraction.text.len());
    let passage = opened
        .research()
        .read(
            interrupted.namespace,
            &interrupted.document_id,
            Some(&interrupted.revision),
            0,
            32 * 1024,
        )
        .await
        .unwrap();
    assert_eq!(passage.text(), interrupted.extraction.text);
    assert!(
        opened
            .blob_available(&interrupted.evidence_hash.to_hex())
            .await,
        "the evidence arrived after the reopen"
    );
    let figure = eventually_value("the figure after reopen", || async {
        opened
            .research()
            .figure(
                interrupted.namespace,
                &interrupted.document_id,
                &interrupted.revision,
                1,
            )
            .await
            .ok()
    })
    .await;
    assert_eq!(figure.bytes, interrupted.extraction.figures[1].bytes);
    assert_eq!(figure.mime, "image/jpeg");
    assert_eq!(figure.unit, Some(2));
    let phrase = "le coût total est 1 250 euros";
    let found = opened
        .research()
        .find(
            interrupted.namespace,
            &interrupted.document_id,
            phrase,
            1,
            0,
        )
        .await
        .unwrap();
    assert_eq!(found[0].quote(), phrase);
    assert_eq!(found[0].citation.revision, interrupted.revision);

    // Recovering the evidence also released the work that was waiting for it:
    // the document the reopened peer had evicted from its index while the
    // evidence was missing is indexed again from the bytes that arrived, with
    // no extraction of its own.
    eventually("the recovered document to be searchable", || async {
        opened
            .research()
            .search(interrupted.namespace, "figures", 10)
            .await
            .map(|response| {
                response
                    .hits
                    .iter()
                    .any(|hit| hit.document_id == interrupted.document_id)
            })
            .unwrap_or_default()
    })
    .await;

    opened.close().await;
    interrupted.importer.close().await;
}

/// A search hit for a multi-byte word quotes the exact bytes it matched.
///
/// The index stores UTF-8 text and milli reports match positions into it; the
/// hit's excerpt, quote and citation must stay on character boundaries so a
/// peer can open the hit it clicked.
#[tokio::test(flavor = "multi_thread")]
async fn a_joining_peer_searches_a_multibyte_word_with_exact_offsets() {
    let a = Peer::new().await;
    let namespace = a.collection("Multibyte search").await;
    let report = a
        .state
        .pipeline
        .import_files(namespace, vec![a.path("unicode.pdf", UNICODE_PDF)])
        .await;
    let document_id = report.imported[0].document_id.clone();
    let revision = wait_ready(&a, namespace, &document_id)
        .await
        .revision()
        .unwrap()
        .to_string();
    let ticket = a.share(namespace).await;
    let b = Peer::new().await;
    assert_eq!(b.join(&ticket).await, namespace);
    wait_outline(&b, namespace, &document_id).await;
    eventually("the joining peer's index", || async {
        b.research()
            .search(namespace, "figures", 10)
            .await
            .map(|response| {
                response
                    .hits
                    .iter()
                    .any(|hit| hit.document_id == document_id)
            })
            .unwrap_or_default()
    })
    .await;

    let hits = b.research().search(namespace, "café", 10).await.unwrap();
    let hit = hits
        .hits
        .iter()
        .find(|hit| hit.document_id == document_id)
        .unwrap_or_else(|| panic!("the document is not in the hits: {hits:?}"));
    assert_eq!(hit.revision, revision);
    assert_eq!(
        hit.passage.quote().to_lowercase(),
        "café",
        "the hit quotes the exact matched bytes"
    );
    let quoted = hit.quote.clone().expect("a body hit has a body quote");
    assert_eq!(quoted.revision, revision);
    let opened = b.research().citation(namespace, &quoted, 20).await.unwrap();
    assert_eq!(opened.quote().to_lowercase(), "café");
    assert_eq!(opened.citation.revision, revision);

    a.close().await;
    b.close().await;
}

/// Content a peer received over sync is still there after a restart, offline.
///
/// The original, the evidence and the figures were downloaded during the first
/// session. Both peers are shut down, so the reopened peer has no peer to ask for
/// anything: what it reads is exactly what the shutdown left on disk.
#[tokio::test(flavor = "multi_thread")]
async fn synced_content_survives_a_peer_restart() {
    let a = Peer::new().await;
    let namespace = a.collection("Durable sync").await;
    let report = a
        .state
        .pipeline
        .import_files(namespace, vec![a.path("unicode.pdf", UNICODE_PDF)])
        .await;
    let document_id = report.imported[0].document_id.clone();
    let revision = wait_ready(&a, namespace, &document_id)
        .await
        .revision()
        .unwrap()
        .to_string();
    let ticket = a.share(namespace).await;

    let b = Peer::new().await;
    assert_eq!(b.join(&ticket).await, namespace);
    wait_outline(&b, namespace, &document_id).await;
    wait_original(&b, namespace, &document_id, UNICODE_PDF).await;
    let figure = eventually_value("the figure before restart", || async {
        b.research()
            .figure(namespace, &document_id, &revision, 1)
            .await
            .ok()
    })
    .await;
    eventually("the joining peer's index before restart", || async {
        b.research()
            .search(namespace, "figures", 10)
            .await
            .map(|response| !response.hits.is_empty())
            .unwrap_or_default()
    })
    .await;

    let importer_text = a
        .research()
        .read(namespace, &document_id, None, 0, usize::MAX)
        .await
        .unwrap()
        .text();

    // The importer goes away first, so nothing that follows can be downloaded.
    a.close().await;
    let temp = b.stop().await;

    let opened = Peer::open(temp).await;
    opened.state.restore_configs_from_settings().await.unwrap();

    assert_eq!(
        opened.original(namespace, &document_id).await.as_deref(),
        Some(UNICODE_PDF),
        "the downloaded original survives the restart"
    );
    let outline = opened
        .research()
        .outline(namespace, &document_id)
        .await
        .unwrap();
    assert_eq!(outline.revision, revision);
    assert_eq!(outline.name, "unicode.pdf");
    assert_eq!(outline.text_bytes, importer_text.len());
    let offline_text = opened
        .research()
        .read(namespace, &document_id, None, 0, usize::MAX)
        .await
        .unwrap()
        .text();
    assert_eq!(
        offline_text, importer_text,
        "the evidence is the importer's text, read offline"
    );
    let offlined_figure = opened
        .research()
        .figure(namespace, &document_id, &revision, 1)
        .await
        .unwrap();
    assert_eq!(offlined_figure.bytes, figure.bytes);
    assert_eq!(offlined_figure.mime, "image/jpeg");
    assert_eq!(offlined_figure.unit, Some(2));

    let hits = opened
        .research()
        .search(namespace, "figures", 10)
        .await
        .unwrap();
    let hit = hits
        .hits
        .iter()
        .find(|hit| hit.document_id == document_id)
        .unwrap_or_else(|| panic!("the document is not in the hits: {hits:?}"));
    assert_eq!(hit.revision, revision);
    assert_eq!(hit.passage.quote().to_lowercase(), "figures");

    opened.close().await;
}
