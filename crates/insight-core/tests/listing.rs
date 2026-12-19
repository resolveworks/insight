//! The agent browses the same indexed catalog as Documents.

mod xberg_support;

use insight_core::storage::{
    membership_key, selection_key, FileRecord, Membership, SelectionRecord,
};
use insight_core::tools::{BrowseArgs, BrowseCollection, ToolState};
use insight_core::{FilePage, FileStatus};
use iroh_blobs::Hash;
use iroh_docs::NamespaceId;
use rig::tool::{Tool, ToolContext};
use xberg_support::{text_extraction, App};

async fn browse_collection(app: &App, namespace: NamespaceId) -> FilePage {
    let state = ToolState::new(&app.state, namespace.to_string(), Default::default());
    BrowseCollection::new(state)
        .call(&mut ToolContext::new(), BrowseArgs::default())
        .await
        .unwrap()
        .page
}

#[tokio::test]
async fn browse_collection_pages_and_filters_the_visible_catalog() {
    let app = App::new().await;
    let ns = app.collection("Catalog").await;
    {
        let storage = &app.state.storage;
        let doc = storage.docs().open(ns).await.unwrap().unwrap();
        let author = storage.docs().author_default().await.unwrap();
        for number in (0..27).rev() {
            let id = Hash::new(number.to_string().as_bytes()).to_hex();
            let record = FileRecord {
                name: format!("file-{number:02}.txt"),
                imported_by: author,
                imported_at: "2026-01-01T00:00:00Z".to_string(),
                membership: Membership::Active,
            };
            doc.set_bytes(
                author,
                membership_key(&id),
                serde_json::to_vec(&record).unwrap(),
            )
            .await
            .unwrap();
        }
        doc.close().await.unwrap();
        storage
            .trash_file(ns, &Hash::new(b"0").to_hex())
            .await
            .unwrap();
    }
    app.state.watch_namespace(ns).await.unwrap();
    app.wait_for_pipeline_idle(ns).await;
    app.state.pipeline.unwatch(&ns).await.unwrap();
    // This member is already known to iroh, but not yet to Files.
    app.membership_without_content(ns, "new.txt").await;
    let browse = BrowseCollection::new(ToolState::new(
        &app.state,
        ns.to_string(),
        Default::default(),
    ));
    let page = async |filename: Option<&str>, offset| {
        browse
            .call(
                &mut ToolContext::new(),
                BrowseArgs {
                    filename: filename.map(str::to_owned),
                    offset,
                },
            )
            .await
            .unwrap()
    };
    let first = page(None, None).await;
    assert_eq!(first.page.total, 26);
    assert_eq!(first.page.next_offset, Some(25));
    assert_eq!(first.page.files, app.files(ns, false, 0, 25).files);
    assert_eq!(first.page.files[0].name.as_deref(), Some("file-01.txt"));
    let last = page(None, first.page.next_offset).await;
    assert_eq!(last.page.total, 26);
    assert_eq!(last.page.next_offset, None);
    assert_eq!(last.page.files, app.files(ns, false, 25, 25).files);
    assert_eq!(last.sources, [26]);
    let filtered = page(Some("file 26"), None).await;
    assert_eq!(filtered.page.total, 1);
    assert_eq!(filtered.page.files, last.page.files);
    assert_eq!(filtered.sources, last.sources);
    let end = page(Some("file 26"), Some(1)).await;
    assert!(end.page.files.is_empty());
    assert_eq!(end.page.next_offset, None);
    app.stop().await;
}

#[tokio::test]
async fn browse_collection_hides_trash_when_the_record_arrives_under_an_unchanged_hash() {
    let app = App::new().await;
    let ns = app.collection("Waiting").await;
    let id = Hash::new(b"missing original").to_hex();
    let storage = &app.state.storage;
    let author = storage.docs().author_default().await.unwrap();
    let record = FileRecord {
        name: "arrived.txt".to_string(),
        imported_by: author,
        imported_at: "2026-01-01T00:00:00Z".to_string(),
        membership: Membership::Trashed {
            by: author,
            at: "2026-01-02T00:00:00Z".to_string(),
        },
    };
    let bytes = serde_json::to_vec(&record).unwrap();
    let doc = storage.docs().open(ns).await.unwrap().unwrap();
    doc.set_hash(
        author,
        membership_key(&id),
        Hash::new(&bytes),
        bytes.len() as u64,
    )
    .await
    .unwrap();
    doc.close().await.unwrap();
    app.state.watch_namespace(ns).await.unwrap();
    app.wait_for_pipeline_idle(ns).await;
    app.state.pipeline.unwatch(&ns).await.unwrap();

    let waiting = browse_collection(&app, ns).await;
    assert_eq!(waiting.total, 1);
    assert_eq!(waiting.files[0].id, id);
    assert!(waiting.files[0].name.is_none());
    assert_eq!(waiting.files[0].status, FileStatus::WaitingForContent);

    // Complete just the blob, without a new entry or catalog reconciliation.
    app.state.storage.blobs.add_slice(bytes).await.unwrap();
    assert_eq!(app.head(ns, &id).await.record, Some(record));
    assert_eq!(browse_collection(&app, ns).await.files, waiting.files);

    app.state.watch_namespace(ns).await.unwrap();
    app.wait_for_pipeline_idle(ns).await;
    let preview = browse_collection(&app, ns).await;
    assert_eq!(preview.total, 0);
    assert!(preview.files.is_empty());
    app.stop().await;
}

#[tokio::test]
async fn browse_collection_reports_coverage_for_the_indexed_revision() {
    let app = App::new().await;
    let ns = app.collection("Selections").await;
    let id = app
        .known_file(
            ns,
            "long.txt",
            b"original",
            text_extraction(&"word ".repeat(66_000)),
        )
        .await;
    app.state.watch_namespace(ns).await.unwrap();
    app.wait_for_pipeline_idle(ns).await;
    let page = browse_collection(&app, ns).await;
    assert_eq!(page.files[0].partially_indexed, Some(true));

    // Select a readable replacement without indexing it.
    app.state.pipeline.unwatch(&ns).await.unwrap();
    {
        let storage = &app.state.storage;
        let root = storage
            .publish_extraction(ns, &id, text_extraction("Replacement evidence"))
            .await
            .unwrap();
        storage.select_extraction(ns, &id, &root).await.unwrap();
    }
    assert_eq!(browse_collection(&app, ns).await.files, page.files);
    app.state.watch_namespace(ns).await.unwrap();
    app.wait_for_pipeline_idle(ns).await;
    let page = browse_collection(&app, ns).await;
    let file = &page.files[0];
    assert_eq!(file.id, id);
    assert!(matches!(file.status, FileStatus::Selected { .. }));
    assert_eq!(file.partially_indexed, Some(false));

    // A peer's selection can arrive before the artifact it names.
    app.state.pipeline.unwatch(&ns).await.unwrap();
    {
        let storage = &app.state.storage;
        let doc = storage.docs().open(ns).await.unwrap().unwrap();
        let selection = SelectionRecord {
            root: Hash::new(b"still downloading").to_hex(),
            mime: "text/plain".into(),
        };
        doc.set_bytes(
            storage.docs().author_default().await.unwrap(),
            selection_key(&id),
            serde_json::to_vec(&selection).unwrap(),
        )
        .await
        .unwrap();
        doc.close().await.unwrap();
    }
    app.state.watch_namespace(ns).await.unwrap();
    app.wait_for_pipeline_idle(ns).await;
    let page = browse_collection(&app, ns).await;
    assert!(matches!(page.files[0].status, FileStatus::Selected { .. }));
    assert_eq!(page.coverage.waiting, 1);
    assert_eq!(page.files[0].partially_indexed, None);
    app.stop().await;
}
