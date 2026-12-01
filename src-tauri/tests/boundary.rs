//! Public-boundary tests: the commands the frontend invokes, through Tauri's
//! real IPC layer with a mock runtime.
//!
//! Each test drives an app whose `AppState` lives in a temporary data directory
//! and asserts what a caller observes: the serialized return DTO, the structured
//! error code, and the bytes of a binary response. Nothing here reaches into
//! command internals.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tauri::ipc::{CallbackFn, InvokeBody, InvokeResponseBody};
use tauri::test::{mock_builder, mock_context, noop_assets, MockRuntime, INVOKE_KEY};
use tauri::webview::InvokeRequest;
use tauri::{App, Manager, WebviewWindow, WebviewWindowBuilder};

use insight_lib::commands;
use insight_lib::core::{AppEvent, AppState, Config};

/// How long a test waits for the pipeline to extract and index a file.
const PIPELINE_TIMEOUT: Duration = Duration::from_secs(120);

/// An app over a temporary data directory, with its invoke handler installed.
struct Boundary {
    /// Dropped first: it holds a handle to the app.
    webview: WebviewWindow<MockRuntime>,
    /// Kept for the app's lifetime; the webview holds its own handle.
    _app: App<MockRuntime>,
    /// Kept alive so pipeline events have a receiver for the test's duration.
    _events: tokio::sync::mpsc::UnboundedReceiver<AppEvent>,
    /// Dropped last: storage and the search index live under it.
    _data: tempfile::TempDir,
}

impl Boundary {
    fn new() -> Self {
        let data = tempfile::tempdir().unwrap();
        let config = Config {
            data_dir: data.path().to_path_buf(),
            iroh_dir: data.path().join("iroh"),
            search_dir: data.path().join("search"),
            conversations_dir: data.path().join("conversations"),
            settings_file: data.path().join("settings.json"),
        };
        std::fs::create_dir_all(&config.iroh_dir).unwrap();
        std::fs::create_dir_all(&config.search_dir).unwrap();

        let (state, events) =
            tauri::async_runtime::block_on(AppState::new(config)).expect("state should open");

        let app = mock_builder()
            .invoke_handler(tauri::generate_handler![
                commands::collections::get_collections,
                commands::collections::create_collection,
                commands::collections::delete_collection,
                commands::documents::get_documents,
                commands::documents::get_document,
                commands::documents::get_document_outline,
                commands::documents::read_document,
                commands::documents::resolve_citation,
                commands::documents::find_in_document,
                commands::documents::search_documents,
                commands::documents::get_document_figure,
                commands::documents::start_import,
                commands::documents::get_import_capabilities,
                commands::documents::get_pipeline_progress,
                commands::documents::trash_document,
                commands::documents::restore_document,
                commands::documents::retry_extraction,
                commands::documents::process_pending,
                commands::documents::open_document_original,
            ])
            .build(mock_context(noop_assets()))
            .expect("mock app should build");
        app.manage(state);

        let webview = WebviewWindowBuilder::new(&app, "main", Default::default())
            .build()
            .expect("mock webview should build");

        Self {
            webview,
            _app: app,
            _events: events,
            _data: data,
        }
    }

    /// Invoke a command and return its body, or the serialized command error.
    fn invoke(&self, cmd: &str, args: Value) -> Result<InvokeResponseBody, Value> {
        tauri::test::get_ipc_response(
            &self.webview,
            InvokeRequest {
                cmd: cmd.to_string(),
                callback: CallbackFn(0),
                error: CallbackFn(1),
                url: "tauri://localhost".parse().unwrap(),
                body: InvokeBody::Json(args),
                headers: Default::default(),
                invoke_key: INVOKE_KEY.to_string(),
            },
        )
    }

    /// Invoke a command and return its JSON body.
    fn call(&self, cmd: &str, args: Value) -> Result<Value, Value> {
        self.invoke(cmd, args)
            .map(|body| body.deserialize::<Value>().expect("a JSON body"))
    }

    /// Invoke a command that is expected to fail, returning the error object.
    fn call_err(&self, cmd: &str, args: Value) -> Value {
        match self.invoke(cmd, args) {
            Ok(body) => panic!(
                "{cmd} should have failed, got {}",
                body.deserialize::<Value>().unwrap()
            ),
            Err(error) => error,
        }
    }

    fn create_collection(&self, name: &str) -> String {
        let collection = self
            .call("create_collection", json!({ "name": name }))
            .expect("create_collection should succeed");
        collection["id"]
            .as_str()
            .expect("collection id")
            .to_string()
    }

    fn write_file(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self._data.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }

    /// Import files and return the import report.
    fn import(&self, collection: &str, paths: &[PathBuf]) -> Value {
        self.call(
            "start_import",
            json!({
                "collectionId": collection,
                "paths": paths.iter().map(|path| path.display().to_string()).collect::<Vec<_>>(),
            }),
        )
        .expect("start_import should succeed")
    }

    /// Wait until the document's summary reports `status.status == wanted`.
    fn wait_for_status(&self, collection: &str, document_id: &str, wanted: &str) -> Value {
        let deadline = Instant::now() + PIPELINE_TIMEOUT;
        loop {
            let summary = self
                .call(
                    "get_document",
                    json!({ "collectionId": collection, "documentId": document_id }),
                )
                .expect("get_document should succeed");
            if summary["status"]["status"] == wanted {
                return summary;
            }
            assert!(
                Instant::now() < deadline,
                "document {document_id} never reached {wanted}: {summary}"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

fn fixture_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("crates")
        .join("insight-core")
        .join("tests")
        .join("fixtures")
        .join(name)
}

#[test]
fn import_capabilities_report_the_linked_extractor() {
    let boundary = Boundary::new();
    let capabilities = boundary
        .call("get_import_capabilities", json!({}))
        .expect("get_import_capabilities should succeed");

    let extensions: Vec<&str> = capabilities["extensions"]
        .as_array()
        .expect("extensions array")
        .iter()
        .map(|extension| extension.as_str().expect("extension string"))
        .collect();

    for expected in [
        "pdf", "docx", "pptx", "xlsx", "txt", "md", "csv", "png", "jpg",
    ] {
        assert!(
            extensions.contains(&expected),
            "the linked extractor should claim {expected}: {extensions:?}"
        );
    }
    let mut sorted = extensions.clone();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(sorted.len(), extensions.len(), "extensions are unique");
    assert_eq!(
        capabilities["max_original_bytes"].as_u64(),
        Some(512 * 1024 * 1024),
        "the import bound is the one storage enforces"
    );
}

#[test]
fn collections_report_lightweight_counts() {
    let boundary = Boundary::new();
    let empty = boundary
        .call("get_collections", json!({}))
        .expect("get_collections should succeed");
    assert_eq!(empty, json!([]));

    let created = boundary
        .call("create_collection", json!({ "name": "Election files" }))
        .expect("create_collection should succeed");
    assert_eq!(created["name"], "Election files");
    assert_eq!(created["document_count"], 0);
    assert_eq!(created["total_units"], Value::Null);
    let collection = created["id"].as_str().unwrap().to_string();

    let collections = boundary
        .call("get_collections", json!({}))
        .expect("get_collections should succeed");
    assert_eq!(collections.as_array().unwrap().len(), 1);
    assert_eq!(collections[0]["id"], collection.as_str());
    assert_eq!(collections[0]["name"], "Election files");
    assert_eq!(collections[0]["document_count"], 0);
    assert_eq!(collections[0]["total_units"], Value::Null);
    assert!(collections[0]["created_at"].is_string());

    // A file that fails extraction is still a member, and a failed extraction
    // is not counted as units.
    let broken = boundary.write_file("broken.pdf", b"this is not a document");
    let report = boundary.import(&collection, &[broken]);
    assert!(report["failed"].as_array().unwrap().is_empty());
    assert_eq!(report["accepted"].as_array().unwrap().len(), 1);
    let document_id = report["accepted"][0]["document_id"].as_str().unwrap();
    boundary.wait_for_status(&collection, document_id, "failed");

    assert_eq!(collections[0]["document_count"], 0, "before the import");
    let collections = boundary
        .call("get_collections", json!({}))
        .expect("get_collections should succeed");
    assert_eq!(collections[0]["document_count"], 1);
    assert_eq!(collections[0]["total_units"], Value::Null);

    let progress = boundary
        .call("get_pipeline_progress", json!({}))
        .expect("get_pipeline_progress should succeed");
    assert!(progress.is_array());

    // Explicit pipeline actions on a document that is not in that state are
    // refused, not silently queued.
    let not_pending = boundary.call_err(
        "process_pending",
        json!({ "collectionId": collection, "documentId": document_id }),
    );
    assert_eq!(not_pending["code"], "storage_error");
    assert!(not_pending["message"]
        .as_str()
        .unwrap()
        .contains("has no pending extraction"));

    // A failed document can be retried explicitly; that is the one action that
    // re-runs a recorded verdict.
    boundary
        .call(
            "retry_extraction",
            json!({ "collectionId": collection, "documentId": document_id }),
        )
        .expect("retry_extraction should accept a failed document");

    // Opening an original the collection does not record fails before any
    // staging or OS hand-off happens.
    let missing_original = boundary.call_err(
        "open_document_original",
        json!({ "collectionId": collection, "documentId": "0".repeat(64) }),
    );
    assert_eq!(missing_original["code"], "document_not_found");
}

#[test]
fn import_reports_accepted_and_duplicate_members() {
    let boundary = Boundary::new();
    let collection = boundary.create_collection("Duplicates");
    let path = boundary.write_file("note.txt", "One shared original.\n".as_bytes());

    let first = boundary.import(&collection, std::slice::from_ref(&path));
    let first = &first["accepted"][0];
    assert_eq!(first["duplicate"], false);
    assert_eq!(first["name"], "note.txt");
    assert_eq!(first["summary"]["name"], "note.txt");
    assert!(first["path"].as_str().unwrap().ends_with("note.txt"));
    let document_id = first["document_id"].as_str().unwrap().to_string();

    let second = boundary.import(
        &collection,
        &[path, boundary._data.path().join("missing.pdf")],
    );
    let accepted = second["accepted"].as_array().unwrap();
    assert_eq!(accepted.len(), 1, "the missing file is reported separately");
    assert_eq!(accepted[0]["document_id"], document_id.as_str());
    assert_eq!(accepted[0]["duplicate"], true);
    assert_eq!(accepted[0]["name"], "note.txt");

    let failed = second["failed"].as_array().unwrap();
    assert_eq!(failed.len(), 1);
    assert!(failed[0]["path"].as_str().unwrap().ends_with("missing.pdf"));
    assert!(!failed[0]["message"].as_str().unwrap().is_empty());

    let page = boundary
        .call(
            "get_documents",
            json!({ "collectionId": collection, "includeTrashed": false, "offset": 0, "limit": 10 }),
        )
        .expect("get_documents should succeed");
    assert_eq!(page["total"], 1, "identical bytes are one member");
    assert_eq!(page["documents"][0]["id"], document_id.as_str());
}

#[test]
fn reads_citations_and_finds_share_one_revision() {
    let boundary = Boundary::new();
    let collection = boundary.create_collection("Reader");
    let text = "Préface: the Café agrees.\nAnother CAFÉ said so.\n";
    let path = boundary.write_file("cafe.txt", text.as_bytes());

    let report = boundary.import(&collection, &[path]);
    let document_id = report["accepted"][0]["document_id"]
        .as_str()
        .unwrap()
        .to_string();

    let summary = boundary.wait_for_status(&collection, &document_id, "ready");
    assert_eq!(summary["membership"]["state"], "active");
    assert_eq!(summary["status"]["mime"], "text/plain");

    let outline = boundary
        .call(
            "get_document_outline",
            json!({ "collectionId": collection, "documentId": document_id }),
        )
        .expect("get_document_outline should succeed");
    assert_eq!(outline["document_id"], document_id.as_str());
    assert_eq!(outline["name"], "cafe.txt");
    assert_eq!(outline["mime"], "text/plain");
    assert!(outline["text_bytes"].as_u64().unwrap() > 0);
    assert_eq!(
        outline["units"],
        Value::Null,
        "a text file has no invented page 1"
    );
    assert_eq!(outline["locations"], json!([]));
    assert_eq!(outline["figures"], json!([]));
    let revision = outline["revision"].as_str().unwrap().to_string();

    let whole = boundary
        .call(
            "read_document",
            json!({
                "collectionId": collection,
                "documentId": document_id,
                "revision": revision,
                "startByte": 0,
                "maxBytes": 4096,
            }),
        )
        .expect("read_document should succeed");
    let extracted: String = whole["segments"]
        .as_array()
        .unwrap()
        .iter()
        .map(|segment| segment["text"].as_str().unwrap())
        .collect();
    assert_eq!(
        extracted.trim_end(),
        text.trim_end(),
        "the evidence is the stored file's text, verbatim"
    );
    assert_eq!(whole["total_bytes"], outline["text_bytes"]);
    assert_eq!(whole["has_more_before"], false);
    assert_eq!(whole["has_more_after"], false);

    let head = boundary
        .call(
            "read_document",
            json!({
                "collectionId": collection,
                "documentId": document_id,
                "revision": revision,
                "startByte": 0,
                "maxBytes": 4,
            }),
        )
        .expect("read_document should succeed");
    assert_eq!(head["citation"]["revision"], revision.as_str());
    assert_eq!(head["citation"]["start_byte"], 0);
    assert_eq!(head["has_more_before"], false);
    assert_eq!(head["has_more_after"], true);
    let shown: String = head["segments"]
        .as_array()
        .unwrap()
        .iter()
        .map(|segment| segment["text"].as_str().unwrap())
        .collect();
    assert_eq!(
        shown, "Pré",
        "a read returns whole UTF-8 bytes, never half a character"
    );

    let matches = boundary
        .call(
            "find_in_document",
            json!({
                "collectionId": collection,
                "documentId": document_id,
                "query": "café",
                "limit": 10,
                "contextBytes": 8,
            }),
        )
        .expect("find_in_document should succeed");
    let matches = matches.as_array().unwrap();
    assert_eq!(matches.len(), 2, "both spellings match case-insensitively");

    let passage = &matches[1];
    let quoted: String = passage["segments"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|segment| segment["highlight"] == true)
        .map(|segment| segment["text"].as_str().unwrap())
        .collect();
    assert_eq!(quoted, "CAFÉ");
    assert_eq!(passage["citation"]["revision"], revision.as_str());
    assert!(passage["has_more_before"].as_bool().unwrap());

    // A passage's citation covers the returned window; the cited bytes are the
    // highlighted segment, so a caller that wants exactly them builds the
    // citation from the segment lengths it already has.
    let segments = passage["segments"].as_array().unwrap();
    let leading: usize = segments
        .iter()
        .take_while(|segment| segment["highlight"] != true)
        .map(|segment| segment["text"].as_str().unwrap().len())
        .sum();
    let cited: usize = segments
        .iter()
        .filter(|segment| segment["highlight"] == true)
        .map(|segment| segment["text"].as_str().unwrap().len())
        .sum();
    let window_start = passage["citation"]["start_byte"].as_u64().unwrap() as usize;
    let mut citation = passage["citation"].clone();
    citation["start_byte"] = json!(window_start + leading);
    citation["end_byte"] = json!(window_start + leading + cited);

    let resolved = boundary
        .call(
            "resolve_citation",
            json!({ "collectionId": collection, "citation": citation, "contextBytes": 8 }),
        )
        .expect("resolve_citation should succeed");
    // The resolved passage's citation is the returned window, which contains
    // the cited bytes; the highlight marks the citation itself.
    assert!(
        resolved["citation"]["start_byte"].as_u64().unwrap()
            <= citation["start_byte"].as_u64().unwrap()
    );
    assert!(
        resolved["citation"]["end_byte"].as_u64().unwrap()
            >= citation["end_byte"].as_u64().unwrap()
    );
    assert_eq!(resolved["citation"]["revision"], revision.as_str());
    let resolved_quote: String = resolved["segments"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|segment| segment["highlight"] == true)
        .map(|segment| segment["text"].as_str().unwrap())
        .collect();
    assert_eq!(resolved_quote, "CAFÉ");

    // The context bound is applied even when the caller asks for everything.
    let bounded = boundary
        .call(
            "resolve_citation",
            json!({ "collectionId": collection, "citation": citation, "contextBytes": 10_000_000 }),
        )
        .expect("resolve_citation should succeed");
    let bounded_text: String = bounded["segments"]
        .as_array()
        .unwrap()
        .iter()
        .map(|segment| segment["text"].as_str().unwrap())
        .collect();
    assert!(
        bounded_text.len() <= 5 + 2 * 2048,
        "context is bounded: {} bytes",
        bounded_text.len()
    );
    assert!(bounded_text.contains("CAFÉ"));
}

#[test]
fn stale_and_out_of_range_reads_are_structured_errors() {
    let boundary = Boundary::new();
    let collection = boundary.create_collection("Stale");
    let path = boundary.write_file("stale.txt", "A short note.\n".as_bytes());
    let report = boundary.import(&collection, &[path]);
    let document_id = report["accepted"][0]["document_id"]
        .as_str()
        .unwrap()
        .to_string();
    boundary.wait_for_status(&collection, &document_id, "ready");

    let stale = boundary.call_err(
        "read_document",
        json!({
            "collectionId": collection,
            "documentId": document_id,
            "revision": "not-the-current-revision",
            "startByte": 0,
            "maxBytes": 10,
        }),
    );
    assert_eq!(stale["code"], "stale_revision");
    assert_eq!(stale["document_id"], document_id.as_str());
    assert_eq!(stale["revision"], "not-the-current-revision");

    let out_of_range = boundary.call_err(
        "read_document",
        json!({
            "collectionId": collection,
            "documentId": document_id,
            "startByte": 10_000,
            "maxBytes": 10,
        }),
    );
    assert_eq!(out_of_range["code"], "invalid_range");

    // A successful document is never retried or re-processed implicitly.
    let not_failed = boundary.call_err(
        "retry_extraction",
        json!({ "collectionId": collection, "documentId": document_id }),
    );
    assert_eq!(not_failed["code"], "storage_error");
    assert!(not_failed["message"]
        .as_str()
        .unwrap()
        .contains("has no failed extraction to retry"));

    let not_pending = boundary.call_err(
        "process_pending",
        json!({ "collectionId": collection, "documentId": document_id }),
    );
    assert_eq!(not_pending["code"], "storage_error");

    let missing = boundary.call_err(
        "get_document",
        json!({ "collectionId": collection, "documentId": "0".repeat(64) }),
    );
    assert_eq!(missing["code"], "document_not_found");

    let missing_read = boundary.call_err(
        "read_document",
        json!({
            "collectionId": collection,
            "documentId": "0".repeat(64),
            "startByte": 0,
            "maxBytes": 10,
        }),
    );
    assert_eq!(missing_read["code"], "document_not_found");
}

#[test]
fn failed_extraction_has_no_readable_passage() {
    let boundary = Boundary::new();
    let collection = boundary.create_collection("Unreadable");
    let path = boundary.write_file("broken.pdf", b"this is not a document");

    let report = boundary.import(&collection, &[path]);
    let document_id = report["accepted"][0]["document_id"]
        .as_str()
        .unwrap()
        .to_string();

    let summary = boundary.wait_for_status(&collection, &document_id, "failed");
    assert_eq!(summary["status"]["kind"], "corrupt");

    let read = boundary.call_err(
        "read_document",
        json!({
            "collectionId": collection,
            "documentId": document_id,
            "startByte": 0,
            "maxBytes": 10,
        }),
    );
    assert_eq!(read["code"], "not_extracted");
    assert_eq!(read["document_id"], document_id.as_str());

    let outline = boundary.call_err(
        "get_document_outline",
        json!({ "collectionId": collection, "documentId": document_id }),
    );
    assert_eq!(outline["code"], "not_extracted");
}

#[test]
fn trash_hides_and_restore_exposes_the_same_evidence() {
    let boundary = Boundary::new();
    let collection = boundary.create_collection("Trash");
    let path = boundary.write_file("trash.txt", "Kept for later.\n".as_bytes());
    let report = boundary.import(&collection, &[path]);
    let document_id = report["accepted"][0]["document_id"]
        .as_str()
        .unwrap()
        .to_string();
    boundary.wait_for_status(&collection, &document_id, "ready");

    let outline = boundary
        .call(
            "get_document_outline",
            json!({ "collectionId": collection, "documentId": document_id }),
        )
        .expect("get_document_outline should succeed");
    let revision = outline["revision"].as_str().unwrap().to_string();

    boundary
        .call(
            "trash_document",
            json!({ "collectionId": collection, "documentId": document_id }),
        )
        .expect("trash_document should succeed");

    let listing = boundary
        .call(
            "get_documents",
            json!({ "collectionId": collection, "includeTrashed": false, "offset": 0, "limit": 10 }),
        )
        .expect("get_documents should succeed");
    assert_eq!(listing["total"], 0);

    let with_trashed = boundary
        .call(
            "get_documents",
            json!({ "collectionId": collection, "includeTrashed": true, "offset": 0, "limit": 10 }),
        )
        .expect("get_documents should succeed");
    assert_eq!(with_trashed["total"], 1);
    assert_eq!(
        with_trashed["documents"][0]["membership"]["state"],
        "trashed"
    );
    assert!(with_trashed["documents"][0]["membership"]["at"].is_string());

    let trashed_read = boundary.call_err(
        "read_document",
        json!({
            "collectionId": collection,
            "documentId": document_id,
            "revision": revision,
            "startByte": 0,
            "maxBytes": 10,
        }),
    );
    assert_eq!(trashed_read["code"], "document_not_found");

    let search = boundary
        .call(
            "search_documents",
            json!({ "collectionId": collection, "query": "Kept", "limit": 10 }),
        )
        .expect("search_documents should succeed");
    assert_eq!(
        search["hits"],
        json!([]),
        "a trashed document is not searchable"
    );

    boundary
        .call(
            "restore_document",
            json!({ "collectionId": collection, "documentId": document_id }),
        )
        .expect("restore_document should succeed");

    let restored = boundary
        .call(
            "get_document_outline",
            json!({ "collectionId": collection, "documentId": document_id }),
        )
        .expect("get_document_outline should succeed");
    assert_eq!(
        restored["revision"],
        revision.as_str(),
        "restoring does not re-extract anything"
    );
}

#[test]
fn listing_pages_are_bounded() {
    let boundary = Boundary::new();
    let collection = boundary.create_collection("Paging");
    let path = boundary.write_file("one.txt", "One.\n".as_bytes());
    boundary.import(&collection, &[path]);

    let empty = boundary
        .call(
            "get_documents",
            json!({ "collectionId": collection, "includeTrashed": false, "offset": 0, "limit": 0 }),
        )
        .expect("get_documents should succeed");
    assert_eq!(empty["total"], 1);
    assert_eq!(empty["documents"], json!([]));

    let beyond = boundary
        .call(
            "get_documents",
            json!({ "collectionId": collection, "includeTrashed": false, "offset": 50, "limit": 10 }),
        )
        .expect("get_documents should succeed");
    assert_eq!(beyond["total"], 1);
    assert_eq!(beyond["documents"], json!([]));
}

#[test]
fn figures_are_bounded_binary_responses() {
    let boundary = Boundary::new();
    let collection = boundary.create_collection("Figures");
    let report = boundary.import(&collection, &[fixture_path("resource.pdf")]);
    let document_id = report["accepted"][0]["document_id"]
        .as_str()
        .unwrap()
        .to_string();
    boundary.wait_for_status(&collection, &document_id, "ready");

    let outline = boundary
        .call(
            "get_document_outline",
            json!({ "collectionId": collection, "documentId": document_id }),
        )
        .expect("get_document_outline should succeed");
    let figures = outline["figures"].as_array().unwrap();
    assert_eq!(figures.len(), 1);
    assert_eq!(figures[0]["occurrence"], 0);
    assert_eq!(figures[0]["mime"], "image/jpeg");
    assert_eq!(figures[0]["unit"], 1);
    let revision = outline["revision"].as_str().unwrap().to_string();

    let body = boundary
        .invoke(
            "get_document_figure",
            json!({
                "collectionId": collection,
                "documentId": document_id,
                "revision": revision,
                "occurrence": 0,
            }),
        )
        .expect("get_document_figure should succeed");
    let bytes = match body {
        InvokeResponseBody::Raw(bytes) => bytes,
        InvokeResponseBody::Json(_) => panic!("a figure is a binary response, not JSON"),
    };
    assert!(bytes.starts_with(&[0xff, 0xd8, 0xff]), "JPEG figure bytes");
    assert!(
        std::fs::read(fixture_path("resource.pdf"))
            .unwrap()
            .windows(bytes.len())
            .any(|window| window == bytes),
        "the response carries the source's encoded image"
    );

    let stale_figure = boundary.call_err(
        "get_document_figure",
        json!({
            "collectionId": collection,
            "documentId": document_id,
            "revision": "not-the-current-revision",
            "occurrence": 0,
        }),
    );
    assert_eq!(stale_figure["code"], "stale_revision");
}

#[test]
fn search_returns_citable_hits() {
    let boundary = Boundary::new();
    let collection = boundary.create_collection("Search");
    let path = boundary.write_file(
        "search.txt",
        "The council agrees on the budget.\n".as_bytes(),
    );
    let report = boundary.import(&collection, &[path]);
    let document_id = report["accepted"][0]["document_id"]
        .as_str()
        .unwrap()
        .to_string();
    boundary.wait_for_status(&collection, &document_id, "ready");

    let deadline = Instant::now() + PIPELINE_TIMEOUT;
    let response = loop {
        let response = boundary
            .call(
                "search_documents",
                json!({ "collectionId": collection, "query": "agrees", "limit": 10 }),
            )
            .expect("search_documents should succeed");
        if response["total_hits"].as_u64().unwrap() >= 1 {
            break response;
        }
        assert!(
            Instant::now() < deadline,
            "the imported document was never indexed: {response}"
        );
        std::thread::sleep(Duration::from_millis(50));
    };

    let hit = &response["hits"][0];
    assert_eq!(hit["document_id"], document_id.as_str());
    assert_eq!(hit["document_name"], "search.txt");
    assert_eq!(hit["partially_indexed"], false);
    assert!(hit["passage"]["citation"]["revision"].is_string());

    let quote = hit["quote"].clone();
    assert!(quote["start_byte"].as_u64().unwrap() < quote["end_byte"].as_u64().unwrap());
    let resolved = boundary
        .call(
            "resolve_citation",
            json!({ "collectionId": collection, "citation": quote, "contextBytes": 16 }),
        )
        .expect("resolve_citation should succeed");
    let quoted: String = resolved["segments"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|segment| segment["highlight"] == true)
        .map(|segment| segment["text"].as_str().unwrap())
        .collect();
    assert_eq!(quoted, "agrees");

    // A hit is scoped: another collection cannot resolve it by the same id.
    let other = boundary.create_collection("Other");
    let wrong_scope = boundary.call_err(
        "resolve_citation",
        json!({ "collectionId": other, "citation": quote, "contextBytes": 16 }),
    );
    assert_eq!(wrong_scope["code"], "document_not_found");
}
