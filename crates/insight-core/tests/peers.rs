//! Representative application wiring over real peers. Synthetic finished
//! extractions deliberately use originals no local parser could read.

use std::future::Future;
use std::time::{Duration, Instant};

use insight_core::extraction::ExtractedFigure;
use insight_core::search::{catalog_window, CatalogWindow};
use insight_core::storage::{doc_key, selection_key, DocumentRecord, Membership, SelectionRecord};
use insight_core::{AppEvent, AppState, Config, Extraction};
use iroh_blobs::{hashseq::HashSeq, Hash};
use iroh_docs::{DocTicket, NamespaceId};
use tempfile::TempDir;
use tokio::sync::mpsc;

struct Peer {
    temp: TempDir,
    state: AppState,
    events: mpsc::UnboundedReceiver<AppEvent>,
}

impl Peer {
    async fn new() -> Self {
        Self::open(tempfile::tempdir().unwrap()).await
    }

    async fn open(temp: TempDir) -> Self {
        let config = Config {
            data_dir: temp.path().to_path_buf(),
            iroh_dir: temp.path().join("iroh"),
            search_dir: temp.path().join("search"),
            conversations_dir: temp.path().join("conversations"),
            settings_file: temp.path().join("settings.json"),
        };
        config.ensure_dirs().unwrap();
        let (state, events) = AppState::new(config).await.unwrap();
        state.restore_configs_from_settings().await.unwrap();
        Self {
            temp,
            state,
            events,
        }
    }

    async fn collection(&self) -> NamespaceId {
        let ns = self
            .state
            .storage
            .read()
            .await
            .create_collection("Shared")
            .await
            .unwrap()
            .0;
        self.state.watch_namespace(ns).await.unwrap();
        ns
    }

    async fn invitation(&self, ns: NamespaceId) -> String {
        let invitation = self
            .state
            .storage
            .read()
            .await
            .share_collection(ns)
            .await
            .unwrap();
        let mut ticket: DocTicket = invitation.parse().unwrap();
        for node in &mut ticket.nodes {
            node.addrs.retain(|addr| !addr.is_relay());
        }
        assert!(ticket.nodes.iter().any(|node| !node.addrs.is_empty()));
        ticket.to_string()
    }

    async fn join(&self, invitation: &str) {
        self.state.join_collection(invitation).await.unwrap();
    }

    async fn publish(&self, ns: NamespaceId, extraction: Extraction) -> (String, String) {
        let path = self.temp.path().join("original.bin");
        std::fs::write(&path, b"not an extractable source format").unwrap();
        let storage = self.state.storage.read().await;
        let prepared = storage.prepare_import(ns, &path).await.unwrap();
        let outcome = storage
            .publish_import(ns, prepared, extraction)
            .await
            .unwrap();
        let root = outcome.document.revision().unwrap().to_string();
        (outcome.document.id, root)
    }

    async fn selected(&self, ns: NamespaceId, id: &str) -> Option<String> {
        self.state
            .storage
            .read()
            .await
            .document_head(ns, id)
            .await
            .unwrap()
            .and_then(|head| head.revision().map(str::to_string))
    }

    fn hits(&self, ns: NamespaceId, query: &str) -> usize {
        insight_core::search::search_index(
            &self.state.search,
            insight_core::search::SearchParams {
                query,
                limit: 10,
                offset: 0,
                collection_id: &ns.to_string(),
            },
        )
        .unwrap()
        .hits
        .len()
    }

    fn page(&self, ns: NamespaceId, query: &str) -> CatalogWindow {
        catalog_window(
            &self.state.search,
            &ns.to_string(),
            false,
            query,
            0,
            25,
            None,
        )
        .unwrap()
    }

    async fn wait_for_catalog_pass(&mut self, ns: NamespaceId) {
        tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                if let AppEvent::CollectionInvalidated { namespace } =
                    self.events.recv().await.unwrap()
                {
                    if namespace == ns {
                        break;
                    }
                }
            }
        })
        .await
        .expect("catalog acquisition should finish");
        eventually("search updates settle", || async {
            self.state
                .pipeline
                .get_progress(&ns.to_string())
                .await
                .is_none_or(|progress| !progress.active)
        })
        .await;
    }

    async fn stop(self) -> TempDir {
        self.state.shutdown().await.unwrap();
        self.temp
    }
}

fn extraction(text: &str, image: &[u8]) -> Extraction {
    Extraction {
        parser: Default::default(),
        mime: "application/octet-stream".into(),
        text: text.into(),
        figures: vec![ExtractedFigure {
            bytes: image.to_vec(),
            mime: "image/png".into(),
        }],
        diagnostics: Default::default(),
    }
}

async fn eventually<F, Fut>(what: &str, mut condition: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    let deadline = Instant::now() + Duration::from_secs(60);
    while !condition().await {
        assert!(Instant::now() < deadline, "timed out: {what}");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn peers_acquire_all_alternatives_and_only_search_the_shared_default() {
    let source = Peer::new().await;
    let target = Peer::new().await;
    let ns = source.collection().await;
    let (id, first) = source
        .publish(ns, extraction("alpha naïve 東京", b"first asset"))
        .await;
    let second = source
        .state
        .storage
        .read()
        .await
        .publish_extraction(ns, &id, extraction("bravo alternative", b"second asset"))
        .await
        .unwrap();
    assert_eq!(
        source.selected(ns, &id).await.as_deref(),
        Some(first.as_str())
    );
    let invitation = source.invitation(ns).await;
    target.join(&invitation).await;
    eventually("all artifacts, including the unselected asset", || async {
        let storage = target.state.storage.read().await;
        storage.artifact_complete(&first).await.unwrap()
            && storage.artifact_complete(&second).await.unwrap()
    })
    .await;
    eventually("default indexed without parsing the original", || async {
        target.hits(ns, "alpha") == 1
    })
    .await;
    assert_eq!(target.hits(ns, "bravo"), 0);

    source
        .state
        .pipeline
        .select_extraction(ns, &id, &second)
        .await
        .unwrap();
    eventually("shared selection indexed", || async {
        target.selected(ns, &id).await.as_deref() == Some(second.as_str())
            && target.hits(ns, "bravo") == 1
            && target.hits(ns, "alpha") == 0
    })
    .await;
    assert!(target
        .state
        .storage
        .read()
        .await
        .artifact_complete(&first)
        .await
        .unwrap());

    source.state.pipeline.trash_document(ns, &id).await.unwrap();
    eventually("peer trash evicts search", || async {
        target.hits(ns, "bravo") == 0
    })
    .await;
    target
        .state
        .pipeline
        .restore_document(ns, &id)
        .await
        .unwrap();
    eventually("peer restore preserves selection", || async {
        source.selected(ns, &id).await.as_deref() == Some(second.as_str())
            && target.hits(ns, "bravo") == 1
    })
    .await;

    source.stop().await;
    let target = Peer::open(target.stop().await).await;
    assert!(target
        .state
        .storage
        .read()
        .await
        .artifact_complete(&first)
        .await
        .unwrap());
    assert!(target
        .state
        .storage
        .read()
        .await
        .artifact_complete(&second)
        .await
        .unwrap());
    assert_eq!(
        target
            .state
            .storage
            .read()
            .await
            .original(ns, &id)
            .await
            .unwrap()
            .unwrap(),
        b"not an extractable source format"
    );
    assert_eq!(target.hits(ns, "bravo"), 1);
    target.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn offline_explicit_selections_converge_without_losing_alternatives() {
    let left = Peer::new().await;
    let right = Peer::new().await;
    let ns = left.collection().await;
    let (id, first) = left
        .publish(ns, extraction("first extraction", b"asset one"))
        .await;
    let second = left
        .state
        .storage
        .read()
        .await
        .publish_extraction(ns, &id, extraction("second extraction", b"asset two"))
        .await
        .unwrap();
    let third = left
        .state
        .storage
        .read()
        .await
        .publish_extraction(ns, &id, extraction("third extraction", b"asset three"))
        .await
        .unwrap();
    let invitation = left.invitation(ns).await;
    right.join(&invitation).await;
    eventually("all alternatives before disconnect", || async {
        right
            .state
            .storage
            .read()
            .await
            .artifact_complete(&third)
            .await
            .unwrap()
            && right.selected(ns, &id).await.as_deref() == Some(first.as_str())
    })
    .await;
    for peer in [&left, &right] {
        let storage = peer.state.storage.read().await;
        let doc = storage.docs().open(ns).await.unwrap().unwrap();
        doc.leave().await.unwrap();
        doc.close().await.unwrap();
    }
    left.state
        .pipeline
        .select_extraction(ns, &id, &second)
        .await
        .unwrap();
    right
        .state
        .pipeline
        .select_extraction(ns, &id, &third)
        .await
        .unwrap();
    left.join(&right.invitation(ns).await).await;
    right.join(&invitation).await;
    eventually("both peers index the same explicit choice", || async {
        let choice = left.selected(ns, &id).await;
        let query = match choice.as_deref() {
            Some(root) if root == second => "second",
            Some(root) if root == third => "third",
            _ => return false,
        };
        right.selected(ns, &id).await == choice
            && left.hits(ns, query) == 1
            && right.hits(ns, query) == 1
    })
    .await;
    for peer in [&left, &right] {
        let roots = peer
            .state
            .storage
            .read()
            .await
            .extraction_roots(ns)
            .await
            .unwrap();
        assert_eq!(roots.len(), 3);
        for root in [&first, &second, &third] {
            assert!(peer
                .state
                .storage
                .read()
                .await
                .artifact_complete(root)
                .await
                .unwrap());
        }
    }
    left.stop().await;
    right.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn reopening_acquires_incomplete_catalog_publications_and_reconciles_the_index() {
    let source = Peer::new().await;
    let target = Peer::new().await;
    let ns = source.collection().await;
    let (id, root) = source
        .publish(ns, extraction("resumed evidence", b"resumed asset"))
        .await;
    let invitation = source.invitation(ns).await;
    // Catalog and root have arrived, but none of the root's children have.
    // No sync/provider is started before shutdown.
    {
        let storage = target.state.storage.read().await;
        let ticket: DocTicket = invitation.parse().unwrap();
        storage.register_collection(&ticket).await.unwrap();
        let doc = storage.docs().open(ns).await.unwrap().unwrap();
        let source_storage = source.state.storage.read().await;
        for entry in source_storage.catalog_entries(ns).await.unwrap() {
            if !entry.key().starts_with(b"extraction/") {
                let bytes = source_storage
                    .blob(&entry.content_hash().to_hex())
                    .await
                    .unwrap()
                    .unwrap();
                storage.blobs.add_slice(bytes).await.unwrap();
            }
            doc.set_hash(
                storage.author_id(),
                entry.key().to_vec(),
                entry.content_hash(),
                entry.content_len(),
            )
            .await
            .unwrap();
        }
        let bytes = source_storage.blob(&root).await.unwrap().unwrap();
        storage.blobs.add_slice(bytes).await.unwrap();
        doc.close().await.unwrap();
        assert!(storage.blob_available(&root).await.unwrap());
        assert!(
            !storage.artifact_complete(&root).await.unwrap(),
            "a root alone is not a finished artifact"
        );
    }
    let target = Peer::open(target.stop().await).await;
    assert_eq!(target.hits(ns, "resumed"), 0);
    target.join(&invitation).await;
    eventually("reopened acquisition and automatic indexing", || async {
        target
            .state
            .storage
            .read()
            .await
            .artifact_complete(&root)
            .await
            .unwrap()
            && target.hits(ns, "resumed") == 1
    })
    .await;
    assert_eq!(
        target.selected(ns, &id).await.as_deref(),
        Some(root.as_str())
    );
    source.stop().await;
    target.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn cached_peer_content_indexes_on_discovery_but_not_on_passive_scans() {
    let source = Peer::new().await;
    let target = Peer::new().await;
    let ns = source.collection().await;
    let (id, root) = source
        .publish(ns, extraction("cached evidence", b"cached asset"))
        .await;
    let invitation = source.invitation(ns).await;
    // All the bytes precede the entries that will name them for this namespace.
    {
        let source = source.state.storage.read().await;
        let target = target.state.storage.read().await;
        for entry in source.catalog_entries(ns).await.unwrap() {
            let hash = entry.content_hash().to_hex();
            let bytes = source.blob(&hash).await.unwrap().unwrap();
            if hash == root {
                for child in HashSeq::new(bytes.clone().into()).unwrap() {
                    let bytes = source.blob(&child.to_hex()).await.unwrap().unwrap();
                    target.blobs.add_slice(bytes).await.unwrap();
                }
            }
            target.blobs.add_slice(bytes).await.unwrap();
        }
        assert!(target.artifact_complete(&root).await.unwrap());
    }
    target.join(&invitation).await;
    eventually(
        "a remote publication using only cached blobs is indexed",
        || async { target.hits(ns, "cached") == 1 },
    )
    .await;
    // Drain the publication work before simulating a dropped index row.
    target.state.pipeline.unwatch(&ns).await.unwrap();
    assert_eq!(
        target
            .state
            .index_worker
            .delete_collection_documents(ns.to_string())
            .await
            .unwrap(),
        1
    );
    assert_eq!(target.hits(ns, "cached"), 0);

    let mut target = Peer::open(target.stop().await).await;
    target.wait_for_catalog_pass(ns).await;
    assert_eq!(
        target.selected(ns, &id).await.as_deref(),
        Some(root.as_str())
    );
    assert_eq!(
        target.hits(ns, "cached"),
        0,
        "startup must not repair search"
    );

    while target.events.try_recv().is_ok() {}
    target.join(&invitation).await;
    target.wait_for_catalog_pass(ns).await;
    assert_eq!(
        target.hits(ns, "cached"),
        0,
        "rejoining must not repair search"
    );
    source.stop().await;
    target.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_remote_selection_with_missing_bytes_hides_old_evidence_but_not_its_file() {
    let source = Peer::new().await;
    let target = Peer::new().await;
    let ns = source.collection().await;
    let (id, first) = source
        .publish(ns, extraction("old evidence", b"old asset"))
        .await;
    let second = source
        .state
        .storage
        .read()
        .await
        .publish_extraction(ns, &id, extraction("replacement evidence", b"new asset"))
        .await
        .unwrap();
    let invitation = source.invitation(ns).await;
    target.join(&invitation).await;
    eventually(
        "the old selection is indexed and the alternative cached",
        || async {
            target.hits(ns, "old") == 1
                && target
                    .state
                    .storage
                    .read()
                    .await
                    .artifact_complete(&second)
                    .await
                    .unwrap()
        },
    )
    .await;

    let bytes = serde_json::to_vec(&SelectionRecord {
        root: second.clone(),
        mime: "application/octet-stream".into(),
    })
    .unwrap();
    let replacement = Hash::new(&bytes);
    {
        // Publish the new selection's entry, withholding its body.
        let storage = source.state.storage.read().await;
        let doc = storage.docs().open(ns).await.unwrap().unwrap();
        doc.set_hash(
            storage.author_id(),
            selection_key(&id).into_bytes(),
            replacement,
            bytes.len() as u64,
        )
        .await
        .unwrap();
        doc.close().await.unwrap();
    }
    eventually(
        "the unreadable selection hides the old text but remains findable by filename",
        || async {
            let named = target.selected(ns, &id).await;
            named.as_deref() == Some(replacement.to_hex().as_str())
                && target.hits(ns, "old") == 0
                && target.page(ns, "original").total == 1
        },
    )
    .await;
    assert_eq!(target.hits(ns, "replacement"), 0);

    // No new entry is inserted. Acquisition on rejoin makes the selection
    // usable and indexes the already-cached alternative.
    source
        .state
        .storage
        .read()
        .await
        .blobs
        .add_slice(bytes)
        .await
        .unwrap();
    target.join(&invitation).await;
    eventually("the acquired selection is indexed", || async {
        target.selected(ns, &id).await.as_deref() == Some(second.as_str())
            && target.hits(ns, "replacement") == 1
    })
    .await;

    // Selecting the first revision again names the same body that the peer
    // acquired initially. The new entry still changes what search should see.
    source
        .state
        .pipeline
        .select_extraction(ns, &id, &first)
        .await
        .unwrap();
    eventually(
        "the cached selection changes search on discovery",
        || async { target.hits(ns, "old") == 1 && target.hits(ns, "replacement") == 0 },
    )
    .await;
    source.stop().await;
    target.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn discovered_membership_appears_before_its_filename_and_without_evidence() {
    let source = Peer::new().await;
    let target = Peer::new().await;
    let ns = source.collection().await;
    let id = Hash::new(b"remote-only original").to_hex();
    let bytes = {
        let storage = source.state.storage.read().await;
        let author = storage.author_id();
        let record = DocumentRecord {
            name: "April invoices.pdf".into(),
            imported_by: author,
            imported_at: "2026-01-01T00:00:00Z".into(),
            membership: Membership::Active,
        };
        let bytes = serde_json::to_vec(&record).unwrap();
        let doc = storage.docs().open(ns).await.unwrap().unwrap();
        doc.set_hash(
            author,
            doc_key(&id).into_bytes(),
            Hash::new(&bytes),
            bytes.len() as u64,
        )
        .await
        .unwrap();
        doc.close().await.unwrap();
        bytes
    };
    let invitation = source.invitation(ns).await;
    target.join(&invitation).await;
    eventually("entry without its body is browsable", || async {
        target
            .page(ns, "")
            .documents
            .iter()
            .any(|row| row.id == id && row.name.is_none() && row.membership.is_none())
    })
    .await;
    assert_eq!(target.page(ns, "invoices").total, 0);
    // Same iroh entry; only its membership body becomes downloadable on rejoin.
    source
        .state
        .storage
        .read()
        .await
        .blobs
        .add_slice(bytes)
        .await
        .unwrap();
    target.join(&invitation).await;
    eventually(
        "downloaded filename matches without a selected extraction",
        || async {
            target.page(ns, "invoices").documents.iter().any(|row| {
                row.id == id
                    && row.is_active()
                    && row.status == insight_core::DocumentStatus::WaitingForContent
            })
        },
    )
    .await;
    assert_eq!(target.hits(ns, "invoices"), 0);
    target.stop().await;
    source.stop().await;
}

enum Teardown {
    Quit,
    Remove,
}

// Keep the watchdog outside the peer's runtime: dropping a deadlocked iroh
// replica can itself block while joining the replica thread.
async fn check_teardown(action: Teardown) {
    let (done, finished) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        during_insert_burst(action);
        let _ = done.send(());
    });
    tokio::time::timeout(Duration::from_secs(30), finished)
        .await
        .expect("timed out testing watcher teardown during an insert burst")
        .expect("peer thread failed");
}

#[tokio::main(flavor = "current_thread")]
async fn during_insert_burst(action: Teardown) {
    let mut peer = Peer::new().await;
    let ns = peer.collection().await;
    peer.wait_for_catalog_pass(ns).await;
    let (writer, author) = {
        let storage = peer.state.storage.read().await;
        (
            storage.docs().open(ns).await.unwrap().unwrap(),
            storage.author_id(),
        )
    };
    // Local and remote inserts share the same bounded subscription. Queue
    // more than it can buffer before the watcher gets another turn to read.
    let body = b"pending";
    let hash = Hash::new(body);
    let writes = futures::future::try_join_all((0..512).map(|i| {
        writer.set_hash(
            author,
            doc_key(&format!("{i:064x}")),
            hash,
            body.len() as u64,
        )
    }));
    let teardown = async {
        match action {
            Teardown::Quit => peer.state.shutdown().await,
            Teardown::Remove => peer.state.remove_collection(ns).await,
        }
    };
    tokio::try_join!(biased; tokio::task::unconstrained(writes), writer.close(), teardown).unwrap();
    if let Teardown::Remove = action {
        let storage = peer.state.storage.read().await;
        assert!(!storage.collection_exists(ns).await.unwrap());
        drop(storage);
        peer.stop().await;
    }
}

#[tokio::test]
async fn shutdown_releases_the_watcher_during_an_insert_burst() {
    check_teardown(Teardown::Quit).await;
}

#[tokio::test]
async fn collection_removal_releases_the_watcher_during_an_insert_burst() {
    check_teardown(Teardown::Remove).await;
}
