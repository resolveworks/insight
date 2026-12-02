//! Listings use only current membership/result entries, even after the parsed
//! records have been reused across pages or content arrives behind the same hash.

use insight_core::extraction::FailureKind;
use insight_core::storage::{doc_key, result_key, DocumentRecord, Membership, ResultRecord};
use insight_core::Storage;
use iroh_blobs::Hash;
use iroh_docs::store::Query;

#[tokio::test]
async fn large_listings_keep_order_and_current_totals_across_pages_and_changes() {
    let temp = tempfile::tempdir().unwrap();
    let storage = Storage::open(temp.path()).await.unwrap();
    let (namespace, _) = storage.create_collection("Large collection").await.unwrap();
    let doc = storage.docs().open(namespace).await.unwrap().unwrap();
    let author = storage.author_id();
    // More rows than the old whole-cache eviction threshold. No evidence or
    // original bodies are needed for listing these public collection records.
    const COUNT: usize = 8200;
    for number in (0..COUNT).rev() {
        let id = Hash::new(number.to_string().as_bytes()).to_hex();
        let record = DocumentRecord {
            name: format!("document-{number:05}.txt"),
            imported_by: author,
            imported_at: "2026-01-01T00:00:00Z".to_string(),
            membership: Membership::Active,
        };
        doc.set_bytes(
            author,
            doc_key(&id).into_bytes(),
            serde_json::to_vec(&record).unwrap(),
        )
        .await
        .unwrap();
    }
    let id = Hash::new(b"0").to_hex();
    let ready = ResultRecord::Ready {
        evidence: Hash::new(b"not downloaded").to_hex(),
        mime: "text/plain".to_string(),
    };
    doc.set_bytes(
        author,
        result_key(&id).into_bytes(),
        serde_json::to_vec(&ready).unwrap(),
    )
    .await
    .unwrap();
    doc.close().await.unwrap();

    for offset in [0, 25, COUNT - 25, 0] {
        let page = storage
            .document_page(namespace, false, offset, 25)
            .await
            .unwrap();
        assert_eq!(page.total, COUNT);
        assert_eq!(page.heads.len(), 25);
        for (number, head) in (offset..offset + 25).zip(page.heads) {
            assert_eq!(
                head.record.unwrap().name,
                format!("document-{number:05}.txt")
            );
        }
    }
    let counts = storage.collection_counts(namespace).await.unwrap();
    assert_eq!(counts.documents, COUNT);

    storage.trash_document(namespace, &id).await.unwrap();
    let page = storage.document_page(namespace, false, 0, 1).await.unwrap();
    assert_eq!(page.total, COUNT - 1);
    assert_eq!(
        page.heads[0].record.as_ref().unwrap().name,
        "document-00001.txt"
    );
    assert_eq!(
        storage
            .collection_counts(namespace)
            .await
            .unwrap()
            .documents,
        COUNT - 1
    );
    assert_eq!(
        storage
            .document_page(namespace, true, 0, 1)
            .await
            .unwrap()
            .total,
        COUNT
    );

    storage.restore_document(namespace, &id).await.unwrap();
    assert_eq!(
        storage
            .collection_counts(namespace)
            .await
            .unwrap()
            .documents,
        COUNT
    );
    storage
        .commit_failure(namespace, &id, FailureKind::Corrupt, "cannot extract")
        .await
        .unwrap();
    assert_eq!(
        storage
            .collection_counts(namespace)
            .await
            .unwrap()
            .documents,
        COUNT
    );

    // A result key can disappear, too: a cached Ready/Failed is not history.
    let doc = storage.docs().open(namespace).await.unwrap().unwrap();
    doc.del(author, result_key(&id).into_bytes()).await.unwrap();
    doc.close().await.unwrap();
    let head = storage
        .document_page(namespace, true, 0, 1)
        .await
        .unwrap()
        .heads
        .remove(0);
    assert!(matches!(
        head.result,
        insight_core::storage::ResultState::Pending
    ));

    storage.delete_collection(namespace).await.unwrap();
    assert_eq!(
        storage
            .document_page(namespace, true, 0, 25)
            .await
            .unwrap()
            .total,
        0
    );
    assert_eq!(
        storage
            .collection_counts(namespace)
            .await
            .unwrap()
            .documents,
        0
    );
    storage.shutdown().await.unwrap();
}

#[tokio::test]
async fn membership_content_arriving_under_an_unchanged_hash_refreshes_the_listing() {
    let temp = tempfile::tempdir().unwrap();
    let storage = Storage::open(temp.path()).await.unwrap();
    let (namespace, _) = storage.create_collection("Waiting").await.unwrap();
    let id = Hash::new(b"missing original").to_hex();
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
    let hash = Hash::new(&bytes);
    let doc = storage.docs().open(namespace).await.unwrap().unwrap();
    doc.set_hash(author, doc_key(&id).into_bytes(), hash, bytes.len() as u64)
        .await
        .unwrap();

    let waiting = storage
        .document_page(namespace, false, 0, 25)
        .await
        .unwrap();
    assert_eq!(waiting.total, 1);
    assert!(waiting.heads[0].record.is_none());

    // Complete just the blob, without a new entry or notification to storage.
    let held = storage.blobs.add_slice(&bytes).temp_tag().await.unwrap();
    assert_eq!(held.hash(), hash);
    assert_eq!(
        doc.get_one(Query::single_latest_per_key().key_exact(doc_key(&id)))
            .await
            .unwrap()
            .unwrap()
            .content_hash(),
        hash
    );
    assert_eq!(
        storage
            .document_page(namespace, false, 0, 25)
            .await
            .unwrap()
            .total,
        0
    );
    let all = storage.document_page(namespace, true, 0, 25).await.unwrap();
    assert_eq!(all.total, 1);
    assert_eq!(all.heads[0].record.as_ref().unwrap().name, "arrived.txt");
    assert_eq!(
        storage
            .collection_counts(namespace)
            .await
            .unwrap()
            .documents,
        0
    );
    doc.close().await.unwrap();
    storage.shutdown().await.unwrap();
}
