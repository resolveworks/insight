//! Acknowledged local writes survive process exit without app shutdown.

mod xberg_support;

use std::{env, fs, path::Path, process};

use iroh_docs::NamespaceId;
use tokio::{process::Command, time::timeout};
use xberg_support::{App, NOTE_TXT, WAIT};

const CHILD_DIR: &str = "INSIGHT_RESTART_CHILD_DIR";
const CHILD_COLLECTION: &str = "INSIGHT_RESTART_CHILD_COLLECTION";
const ACKNOWLEDGED: i32 = 42;
const NOTE_NAME: &str = "note.txt";

async fn child_profile() -> Option<(App, NamespaceId)> {
    let dir = env::var_os(CHILD_DIR)?;
    let collection = env::var(CHILD_COLLECTION).unwrap().parse().unwrap();
    Some((App::at(Path::new(&dir)).await, collection))
}

// Run the mutation in a separate process. Only an explicit exit after success
// counts, not a panic, a normal test return or a filter matching zero tests.
async fn run_child(test: &str, dir: &Path, collection: NamespaceId) {
    let output = timeout(
        WAIT,
        Command::new(env::current_exe().unwrap())
            .args(["--exact", test, "--nocapture"])
            .env(CHILD_DIR, dir)
            .env(CHILD_COLLECTION, collection.to_string())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .expect("child did not exit in time")
    .expect("failed to run child");
    assert_eq!(
        output.status.code(),
        Some(ACKNOWLEDGED),
        "{test} child did not acknowledge the write\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn acknowledged_import_survives_abrupt_exit() {
    if let Some((app, collection)) = child_profile().await {
        app.import_file(collection, NOTE_NAME, NOTE_TXT).await;
        process::exit(ACKNOWLEDGED);
    }

    let temp = tempfile::tempdir().unwrap();
    let app = App::at(temp.path()).await;
    let collection = app.collection("Notes").await;
    app.stop().await;
    run_child(
        "acknowledged_import_survives_abrupt_exit",
        temp.path(),
        collection,
    )
    .await;
    fs::remove_file(temp.path().join(NOTE_NAME)).unwrap();

    // Read authoritative storage, not the disposable search catalog.
    let reopened = App::at(temp.path()).await;
    let id = iroh_blobs::Hash::new(NOTE_TXT).to_hex();
    let head = reopened.head(collection, &id).await;
    let record = head
        .record
        .expect("membership must be readable after restart");
    assert!(record.is_active());
    assert_eq!(record.name, NOTE_NAME);
    assert_eq!(
        reopened.original(collection, &id).await.as_deref(),
        Some(NOTE_TXT)
    );
    assert_eq!(
        reopened.extraction(collection, &id).await.markdown,
        "first line of the note second line of the note\n"
    );
    reopened.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn acknowledged_trash_survives_abrupt_exit() {
    if let Some((app, collection)) = child_profile().await {
        // Unlike import, this write has no subsequent readback or indexing
        // that could incidentally commit the pending replica transaction.
        let storage = app.state.storage.read().await;
        let id = iroh_blobs::Hash::new(NOTE_TXT).to_hex();
        storage.trash_document(collection, &id).await.unwrap();
        process::exit(ACKNOWLEDGED);
    }

    let temp = tempfile::tempdir().unwrap();
    let app = App::at(temp.path()).await;
    let collection = app.collection("Notes").await;
    let id = app.import_file(collection, NOTE_NAME, NOTE_TXT).await;
    app.stop().await;
    run_child(
        "acknowledged_trash_survives_abrupt_exit",
        temp.path(),
        collection,
    )
    .await;

    let reopened = App::at(temp.path()).await;
    let head = reopened.head(collection, &id).await;
    assert!(!head.record.unwrap().is_active());
    reopened.stop().await;
}
