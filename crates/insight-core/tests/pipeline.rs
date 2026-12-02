//! Local publication and automatic indexing through the application boundary.

use insight_core::{AppState, Config};
use std::time::{Duration, Instant};

async fn app() -> (tempfile::TempDir, AppState) {
    let temp = tempfile::tempdir().unwrap();
    let config = Config {
        data_dir: temp.path().to_path_buf(),
        iroh_dir: temp.path().join("iroh"),
        search_dir: temp.path().join("search"),
        conversations_dir: temp.path().join("conversations"),
        settings_file: temp.path().join("settings.json"),
    };
    config.ensure_dirs().unwrap();
    let (state, _) = AppState::new(config).await.unwrap();
    (temp, state)
}

#[tokio::test(flavor = "multi_thread")]
async fn only_completed_imports_are_shared_and_additional_extraction_is_explicit() {
    let (temp, state) = app().await;
    let ns = state
        .storage
        .read()
        .await
        .create_collection("Local")
        .await
        .unwrap()
        .0;
    let good = temp.path().join("note.txt");
    let broken = temp.path().join("broken.pdf");
    let missing = temp.path().join("missing.txt");
    std::fs::write(&good, b"published evidence").unwrap();
    std::fs::write(&broken, b"not a PDF").unwrap();
    let report = state
        .pipeline
        .import_files(ns, vec![broken, good.clone(), missing])
        .await;
    assert_eq!(report.failed.len(), 2);
    assert_eq!(report.imported.len(), 1);
    let id = &report.imported[0].document_id;
    let roots = state
        .storage
        .read()
        .await
        .extraction_roots(ns)
        .await
        .unwrap();
    assert_eq!(roots.len(), 1);
    let first = roots[0].1.clone();
    let heads = state.storage.read().await.document_heads(ns).await.unwrap();
    assert_eq!(heads.len(), 1, "parser failure never published membership");
    assert_eq!(heads[0].revision(), Some(first.as_str()));
    assert_eq!(
        state
            .storage
            .read()
            .await
            .original(ns, id)
            .await
            .unwrap()
            .unwrap(),
        b"published evidence"
    );
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let identity = state
            .index_worker
            .indexed_identity(&ns.to_string(), id)
            .await
            .unwrap();
        if identity.as_ref().is_some_and(|(root, _)| root == &first) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "completed import was never indexed"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let duplicate = state.pipeline.import_files(ns, vec![good]).await;
    assert!(duplicate.imported[0].duplicate);
    assert_eq!(
        state
            .storage
            .read()
            .await
            .extraction_roots(ns)
            .await
            .unwrap()
            .len(),
        1
    );
    state.pipeline.create_extraction(ns, id).await.unwrap();
    assert_eq!(
        state
            .storage
            .read()
            .await
            .extraction_roots(ns)
            .await
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        state
            .storage
            .read()
            .await
            .document_head(ns, id)
            .await
            .unwrap()
            .unwrap()
            .revision(),
        Some(first.as_str())
    );
    let progress = state.pipeline.get_progress(&ns.to_string()).await.unwrap();
    assert_eq!(progress.extract.failed, 1);
    assert_eq!(progress.extract.completed, 2);
    state.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn successfully_empty_extraction_is_published_and_failed_staging_is_not_resumed() {
    let (temp, state) = app().await;
    let ns = state
        .storage
        .read()
        .await
        .create_collection("Empty")
        .await
        .unwrap()
        .0;
    let blank = temp.path().join("blank.pdf");
    std::fs::write(&blank, include_bytes!("fixtures/blank.pdf")).unwrap();
    let report = state.pipeline.import_files(ns, vec![blank]).await;
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    let head = state
        .storage
        .read()
        .await
        .document_head(ns, &report.imported[0].document_id)
        .await
        .unwrap()
        .unwrap();
    let evidence = state
        .storage
        .read()
        .await
        .evidence(ns, &head)
        .await
        .unwrap()
        .unwrap();
    assert!(evidence.text.is_empty());
    let interrupted = temp.path().join("interrupted.txt");
    std::fs::write(&interrupted, b"unpublished source").unwrap();
    let prepared = state
        .storage
        .read()
        .await
        .prepare_import(ns, &interrupted)
        .await
        .unwrap();
    let unpublished_id = prepared.document_id.clone();
    drop(prepared);
    state
        .pipeline
        .resume_collection(ns, &state.search)
        .await
        .unwrap();
    assert!(state
        .storage
        .read()
        .await
        .document_head(ns, &unpublished_id)
        .await
        .unwrap()
        .is_none());
    assert_eq!(
        state
            .storage
            .read()
            .await
            .extraction_roots(ns)
            .await
            .unwrap()
            .len(),
        1
    );
    state.shutdown().await.unwrap();
}
