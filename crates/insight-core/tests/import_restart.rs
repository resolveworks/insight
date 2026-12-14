//! Durability and search recovery after an app restart.

mod xberg_support;

use std::{env, fs, path::Path, process, time::Duration};

use iroh_docs::NamespaceId;
use tokio::{
    process::Command,
    sync::oneshot,
    time::{sleep, timeout, Instant},
};
use xberg_support::{text_extraction, App, NOTE_TXT, WAIT};

const CHILD_DIR: &str = "INSIGHT_RESTART_CHILD_DIR";
const CHILD_COLLECTION: &str = "INSIGHT_RESTART_CHILD_COLLECTION";
const ACKNOWLEDGED: i32 = 42;
const REVISION_LINE: &str = "acknowledged revision: ";
const NOTE_NAME: &str = "note.txt";
const REPLACEMENT: &str = "Peregrine evidence from a retained extraction.";

async fn child_profile() -> Option<(App, NamespaceId)> {
    let dir = env::var_os(CHILD_DIR)?;
    let collection = env::var(CHILD_COLLECTION).unwrap().parse().unwrap();
    Some((App::at(Path::new(&dir)).await, collection))
}

// Run the mutation in a separate process. Only an explicit exit after success
// counts, not a panic, a normal test return or a filter matching zero tests.
async fn run_child(test: &str, dir: &Path, collection: NamespaceId) -> String {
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
    String::from_utf8(output.stdout).unwrap()
}

fn acknowledge_revision(revision: &str) -> ! {
    println!("\n{REVISION_LINE}{revision}");
    process::exit(ACKNOWLEDGED);
}

fn acknowledged_revision(stdout: &str) -> &str {
    stdout
        .lines()
        .find_map(|line| line.strip_prefix(REVISION_LINE))
        .expect("the child must report the acknowledged revision")
}

async fn hold_search_writer(app: &App) -> oneshot::Sender<()> {
    let (locked_tx, locked_rx) = oneshot::channel();
    let (release, release_rx) = oneshot::channel();
    let index = app.state.index_worker.index().unwrap().clone();
    tokio::task::spawn_blocking(move || {
        let _txn = index.write_txn().unwrap();
        locked_tx.send(()).unwrap();
        // If the child panics instead of exiting, dropping the sender unblocks shutdown.
        let _ = release_rx.blocking_recv();
    });
    timeout(WAIT, locked_rx)
        .await
        .expect("the child must acquire the milli writer")
        .unwrap();
    release
}

async fn reopen_at_startup(dir: &Path) -> App {
    // App::at calls AppState::new, but does not restore the startup config.
    let app = App::at(dir).await;
    app.state.restore_configs_from_settings().await.unwrap();
    app
}

async fn assert_index_converges(
    app: &App,
    collection: NamespaceId,
    id: &str,
    revision: &str,
    term: &str,
) {
    app.wait_for_pipeline_idle(collection).await;
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let page = app.documents(collection, false, 0, 10);
        let results = app.search(collection, term, 10).await;
        if page.total == 1
            && matches!(page.documents.as_slice(), [row] if row.id == id
                && row.name.as_deref() == Some(NOTE_NAME)
                && row.is_active()
                && row.partially_indexed == Some(false))
            && results.total_hits == 1
            && matches!(results.hits.as_slice(), [hit] if hit.document_id == id
                && hit.revision == revision
                && hit.quote.as_ref().is_some_and(|quote| quote.revision == revision))
        {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "startup did not recover {id} at {revision}: Documents={page:?}, Research({term:?})={results:?}"
        );
        sleep(Duration::from_millis(25)).await;
    }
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn startup_indexes_an_import_acknowledged_before_abrupt_exit() {
    if let Some((app, collection)) = child_profile().await {
        let _writer = hold_search_writer(&app).await;
        let id = app.import_file(collection, NOTE_NAME, NOTE_TXT).await;
        let retained = app.extraction(collection, &id).await;
        assert_eq!(app.documents(collection, true, 0, 10).total, 0);
        acknowledge_revision(&retained.revision);
    }

    let temp = tempfile::tempdir().unwrap();
    let app = App::at(temp.path()).await;
    let collection = app.collection("Unindexed import").await;
    app.stop().await;
    let stdout = run_child(
        "startup_indexes_an_import_acknowledged_before_abrupt_exit",
        temp.path(),
        collection,
    )
    .await;
    fs::remove_file(temp.path().join(NOTE_NAME)).unwrap();

    let reopened = reopen_at_startup(temp.path()).await;
    let id = iroh_blobs::Hash::new(NOTE_TXT).to_hex();
    let revision = acknowledged_revision(&stdout);
    assert_eq!(
        reopened.extraction(collection, &id).await.revision,
        revision
    );
    assert_index_converges(&reopened, collection, &id, revision, "second").await;
    reopened.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn startup_replaces_stale_search_evidence_after_abrupt_exit() {
    if let Some((app, collection)) = child_profile().await {
        let id = iroh_blobs::Hash::new(NOTE_TXT).to_hex();
        let _writer = hold_search_writer(&app).await;
        let revision = app.commit_text(collection, &id, REPLACEMENT).await;
        acknowledge_revision(&revision);
    }

    let temp = tempfile::tempdir().unwrap();
    let app = App::at(temp.path()).await;
    let collection = app.collection("Stale selection").await;
    let id = app.import_file(collection, NOTE_NAME, NOTE_TXT).await;
    let old = app.extraction(collection, &id).await;
    assert_index_converges(&app, collection, &id, &old.revision, "second").await;
    app.stop().await;
    fs::remove_file(temp.path().join(NOTE_NAME)).unwrap();
    let stdout = run_child(
        "startup_replaces_stale_search_evidence_after_abrupt_exit",
        temp.path(),
        collection,
    )
    .await;

    let reopened = reopen_at_startup(temp.path()).await;
    let revision = acknowledged_revision(&stdout);
    let selected = reopened.extraction(collection, &id).await;
    assert_eq!(selected.revision, revision);
    assert_eq!(selected.markdown, REPLACEMENT);
    assert_index_converges(&reopened, collection, &id, revision, "peregrine").await;
    let stale = reopened.search(collection, "second", 10).await;
    assert_eq!(stale.total_hits, 0, "the old evidence is no longer indexed");
    assert!(stale.hits.is_empty());
    reopened.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn startup_recovers_a_missing_search_directory_from_retained_evidence() {
    let temp = tempfile::tempdir().unwrap();
    let app = App::at(temp.path()).await;
    let collection = app.collection("Missing search directory").await;
    // Parsing the original note cannot produce the published evidence.
    let id = app
        .known_document(
            collection,
            NOTE_NAME,
            NOTE_TXT,
            text_extraction(REPLACEMENT),
        )
        .await;
    let revision = app.extraction(collection, &id).await.revision;
    assert_index_converges(&app, collection, &id, &revision, "peregrine").await;
    let search_dir = app.config.search_dir.clone();
    app.stop().await;
    fs::remove_file(temp.path().join(NOTE_NAME)).unwrap();
    fs::remove_dir_all(search_dir).unwrap();

    let reopened = reopen_at_startup(temp.path()).await;
    let retained = reopened.extraction(collection, &id).await;
    assert_eq!(retained.revision, revision);
    assert_eq!(retained.markdown, REPLACEMENT);
    assert_index_converges(&reopened, collection, &id, &revision, "peregrine").await;
    reopened.stop().await;
}
