//! The agent previews the Documents catalog but does not trust stale rows.

mod xberg_support;

use insight_core::storage::{doc_key, selection_key, DocumentRecord, Membership, SelectionRecord};
use insight_core::tools::{ListDocuments, ListDocumentsArgs, ToolState};
use insight_core::{DocumentPage, DocumentStatus};
use iroh_blobs::Hash;
use iroh_docs::NamespaceId;
use rig::tool::{Tool, ToolContext};
use xberg_support::{text_extraction, App};

async fn list_documents(app: &App, namespace: NamespaceId) -> DocumentPage {
    let state = ToolState::new(&app.state, namespace.to_string(), false, 0);
    ListDocuments::new(state)
        .call(&mut ToolContext::new(), ListDocumentsArgs {})
        .await
        .unwrap()
}

#[tokio::test]
async fn list_documents_uses_the_first_25_visible_catalog_rows_and_catalog_total() {
    let app = App::new().await;
    let ns = app.collection("Catalog").await;
    {
        let storage = app.state.storage.read().await;
        let doc = storage.docs().open(ns).await.unwrap().unwrap();
        let author = storage.author_id();
        for number in (0..27).rev() {
            let id = Hash::new(number.to_string().as_bytes()).to_hex();
            let record = DocumentRecord {
                name: format!("document-{number:02}.txt"),
                imported_by: author,
                imported_at: "2026-01-01T00:00:00Z".to_string(),
                membership: Membership::Active,
            };
            doc.set_bytes(author, doc_key(&id), serde_json::to_vec(&record).unwrap())
                .await
                .unwrap();
        }
        doc.close().await.unwrap();
        storage
            .trash_document(ns, &Hash::new(b"0").to_hex())
            .await
            .unwrap();
    }
    app.state.watch_namespace(ns).await.unwrap();
    app.wait_for_pipeline_idle(ns).await;
    app.state.pipeline.unwatch(&ns).await.unwrap();
    // This member is already known to iroh, but not yet to Documents.
    app.membership_without_content(ns, "new.txt").await;
    let preview = list_documents(&app, ns).await;
    assert_eq!(preview.total, 26);
    assert_eq!(preview.documents.len(), 25);
    assert_eq!(preview.documents, app.documents(ns, false, 0, 25).documents);
    assert_eq!(
        preview.documents[0].name.as_deref(),
        Some("document-01.txt")
    );
    // Hide a named row in iroh, leaving the same 25 candidates in milli.
    app.state
        .storage
        .read()
        .await
        .trash_document(ns, &preview.documents[0].id)
        .await
        .unwrap();
    let stale = list_documents(&app, ns).await;
    assert_eq!(stale.total, 26);
    assert_eq!(
        stale.documents,
        &preview.documents[1..],
        "no stale name or backfill"
    );
    app.stop().await;
}

#[tokio::test]
async fn list_documents_hides_trash_when_the_record_arrives_under_an_unchanged_hash() {
    let app = App::new().await;
    let ns = app.collection("Waiting").await;
    let id = Hash::new(b"missing original").to_hex();
    let storage = app.state.storage.read().await;
    let author = storage.author_id();
    let record = DocumentRecord {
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
    doc.set_hash(author, doc_key(&id), Hash::new(&bytes), bytes.len() as u64)
        .await
        .unwrap();
    doc.close().await.unwrap();
    drop(storage);
    app.state.watch_namespace(ns).await.unwrap();
    app.wait_for_pipeline_idle(ns).await;
    app.state.pipeline.unwatch(&ns).await.unwrap();

    let waiting = list_documents(&app, ns).await;
    assert_eq!(waiting.total, 1);
    assert_eq!(waiting.documents[0].id, id);
    assert!(waiting.documents[0].name.is_none());
    assert_eq!(
        waiting.documents[0].status,
        DocumentStatus::WaitingForContent
    );

    // Complete just the blob, without a new entry or catalog reconciliation.
    app.state
        .storage
        .read()
        .await
        .blobs
        .add_slice(bytes)
        .await
        .unwrap();
    assert_eq!(app.head(ns, &id).await.record, Some(record));
    let preview = list_documents(&app, ns).await;
    assert_eq!(preview.total, 1, "the total is the local catalog count");
    assert!(
        preview.documents.is_empty(),
        "a stale row must not expose trash"
    );
    app.stop().await;
}

#[tokio::test]
async fn list_documents_reports_coverage_only_for_the_selected_revision() {
    let app = App::new().await;
    let ns = app.collection("Selections").await;
    let id = app
        .known_document(
            ns,
            "long.txt",
            b"original",
            text_extraction(&"word ".repeat(66_000)),
        )
        .await;
    app.state.watch_namespace(ns).await.unwrap();
    app.wait_for_pipeline_idle(ns).await;
    let page = list_documents(&app, ns).await;
    assert_eq!(page.documents[0].partially_indexed, Some(true));

    // Select a readable replacement without indexing it.
    app.state.pipeline.unwatch(&ns).await.unwrap();
    {
        let storage = app.state.storage.read().await;
        let root = storage
            .publish_extraction(ns, &id, text_extraction("Replacement evidence"))
            .await
            .unwrap();
        storage.select_extraction(ns, &id, &root).await.unwrap();
    }
    let page = list_documents(&app, ns).await;
    let document = &page.documents[0];
    assert_eq!(document.id, id);
    assert!(matches!(document.status, DocumentStatus::Ready { .. }));
    assert_eq!(document.partially_indexed, None);

    // A peer's selection can arrive before the artifact it names.
    {
        let storage = app.state.storage.read().await;
        let doc = storage.docs().open(ns).await.unwrap().unwrap();
        let selection = SelectionRecord {
            root: Hash::new(b"still downloading").to_hex(),
            mime: "text/plain".into(),
        };
        doc.set_bytes(
            storage.author_id(),
            selection_key(&id),
            serde_json::to_vec(&selection).unwrap(),
        )
        .await
        .unwrap();
        doc.close().await.unwrap();
    }
    let page = list_documents(&app, ns).await;
    assert_eq!(page.documents[0].status, DocumentStatus::WaitingForEvidence);
    assert_eq!(page.documents[0].partially_indexed, None);
    app.stop().await;
}
