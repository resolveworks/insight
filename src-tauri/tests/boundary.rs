//! Public-boundary tests: the commands the frontend invokes, through Tauri's
//! real IPC layer with a mock runtime.
//!
//! Each test drives an app whose `AppState` lives in a temporary data directory
//! and asserts what a caller observes: the serialized return DTO, the structured
//! error code, and the bytes of a binary response. Nothing here reaches into
//! command internals.

use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::{Duration, Instant};

use iroh_docs::NamespaceId;
use serde_json::{json, Value};
use tauri::ipc::{CallbackFn, InvokeBody, InvokeResponseBody};
use tauri::test::{mock_builder, mock_context, noop_assets, MockRuntime, INVOKE_KEY};
use tauri::webview::InvokeRequest;
use tauri::{App, Manager, WebviewWindow, WebviewWindowBuilder};

use insight_lib::commands;
use insight_lib::core::ocr::OcrPreferences;
use insight_lib::core::storage::{doc_key, DocumentRecord, Membership};
use insight_lib::core::{AppEvent, AppState, Config, Storage};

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
                commands::collections::share_collection,
                commands::collections::join_collection,
                commands::collections::remove_collection,
                commands::documents::get_documents,
                commands::documents::get_matching_document_ids,
                commands::documents::preview_document_batch,
                commands::documents::trash_documents,
                commands::documents::reextract_documents,
                commands::documents::get_document,
                commands::documents::get_document_extraction,
                commands::documents::get_document_figure,
                commands::documents::start_import,
                commands::documents::get_import_failures,
                commands::documents::get_import_capabilities,
                commands::documents::trash_document,
                commands::documents::restore_document,
                commands::documents::create_extraction,
                commands::documents::get_extraction_history,
                commands::documents::select_extraction,
                commands::ocr::get_ocr_settings,
                commands::ocr::set_ocr_preferences,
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

    /// Import files and return the request's failures after all paths settle.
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

    fn documents(
        &self,
        collection: &str,
        include_trashed: bool,
        query: &str,
        offset: usize,
        limit: usize,
    ) -> Value {
        self.call(
            "get_documents",
            json!({
                "collectionId": collection, "includeTrashed": include_trashed,
                "query": query, "offset": offset, "limit": limit,
            }),
        )
        .expect("get_documents should succeed")
    }

    /// Read the only active document after asynchronous indexing makes it visible.
    fn only_document(&self, collection: &str) -> Value {
        let page = eventually(
            || self.documents(collection, false, "", 0, 10),
            |page| page["total"] == 1,
        );
        page["documents"][0].clone()
    }

    fn collections(&self) -> Value {
        self.call("get_collections", json!({}))
            .expect("get_collections should succeed")
    }

    fn collection_summary(&self, collection: &str) -> Value {
        self.collections()
            .as_array()
            .unwrap()
            .iter()
            .find(|summary| summary["id"] == collection)
            .expect("collection is listed")
            .clone()
    }

    fn import_failures(&self, collection: &str) -> Value {
        self.call("get_import_failures", json!({ "collectionId": collection }))
            .expect("get_import_failures should succeed")
    }

    /// A collection's replica, for arranging the entries a peer would publish.
    fn collection_doc(&self, collection: &str) -> iroh_docs::api::Doc {
        let app = &self._app;
        tauri::async_runtime::block_on(async {
            let state = app.state::<AppState>();
            let storage = state.storage.read().await;
            let namespace = NamespaceId::from_str(collection).expect("a collection id");
            storage
                .docs()
                .open(namespace)
                .await
                .expect("opening the collection should succeed")
                .expect("the collection is stored")
        })
    }

    /// The author this app writes collection entries with.
    fn author(&self) -> iroh_docs::AuthorId {
        tauri::async_runtime::block_on(async {
            self._app
                .state::<AppState>()
                .storage
                .read()
                .await
                .author_id()
        })
    }

    /// The membership record a collection publishes for a document.
    fn member_record(&self, name: &str) -> Vec<u8> {
        serde_json::to_vec(&DocumentRecord {
            name: name.to_string(),
            imported_by: self.author(),
            imported_at: "2024-01-01T00:00:00Z".to_string(),
            membership: Membership::Active,
        })
        .expect("a membership record serializes")
    }

    /// Write a membership independently of Insight's commands under a second
    /// author, as a peer would. The local catalog isn't updated by this fixture.
    fn write_membership(&self, collection: &str, id: &str, name: &str, membership: Membership) {
        let doc = self.collection_doc(collection);
        let state = self._app.state::<AppState>();
        tauri::async_runtime::block_on(async {
            let author = state
                .storage
                .read()
                .await
                .docs()
                .author_create()
                .await
                .unwrap();
            let body = serde_json::to_vec(&DocumentRecord {
                name: name.into(),
                imported_by: author,
                imported_at: "2024-01-01T00:00:00Z".into(),
                membership,
            })
            .unwrap();
            doc.set_bytes(author, doc_key(id).into_bytes(), body)
                .await
                .unwrap();
            doc.close().await.unwrap();
        });
    }

    fn original_member(
        &self,
        collection: &str,
        name: &str,
        bytes: &[u8],
    ) -> insight_lib::core::storage::PreparedImport {
        let path = self.write_file(name, bytes);
        let state = self._app.state::<AppState>();
        let namespace = NamespaceId::from_str(collection).unwrap();
        let prepared = tauri::async_runtime::block_on(async {
            state
                .storage
                .read()
                .await
                .prepare_import(namespace, &path)
                .await
                .unwrap()
        });
        self.write_membership(collection, &prepared.document_id, name, Membership::Active);
        prepared
    }

    /// Publish a durable membership entry for a document whose record content
    /// has not downloaded, as a peer's entry looks before its bytes arrive.
    ///
    /// The record is hashed into a scratch store, so the entry names real bytes
    /// that this app's store does not have.
    fn add_unknown_member(&self, collection: &str, document_id: &str, name: &str) {
        let content = self.member_record(name);
        let len = content.len() as u64;
        let missing = {
            let scratch = tempfile::tempdir().expect("a scratch directory");
            tauri::async_runtime::block_on(async move {
                let storage = Storage::open(&scratch.path().join("iroh"))
                    .await
                    .expect("a scratch store");
                let (namespace, _) = storage
                    .create_collection("scratch")
                    .await
                    .expect("a scratch collection");
                let doc = storage
                    .docs()
                    .open(namespace)
                    .await
                    .expect("opening the scratch collection should succeed")
                    .expect("the scratch collection is stored");
                let hash = doc
                    .set_bytes(storage.author_id(), b"record".to_vec(), content)
                    .await
                    .expect("writing the record should succeed");
                doc.close()
                    .await
                    .expect("closing the replica should succeed");
                hash
            })
        };

        let doc = self.collection_doc(collection);
        let author = self.author();
        let app = &self._app;
        tauri::async_runtime::block_on(async move {
            doc.set_hash(author, doc_key(document_id).into_bytes(), missing, len)
                .await
                .expect("publishing the membership entry should succeed");
            doc.close()
                .await
                .expect("closing the replica should succeed");
            // set_hash above is local to this fixture, not a remote-insert
            // event. Rebuild the catalog from the injected entry.
            let state = app.state::<AppState>();
            state.rebuild_search_index().await.unwrap();
        });
    }

    fn extraction(&self, collection: &str, document_id: &str) -> Value {
        self.call("get_document_extraction", json!({
            "collectionId": collection, "documentId": document_id, "revision": null, "ranges": [],
        })).expect("the current extraction should be readable")
    }

    fn publish_evidence(&self, collection: &str, document_id: &str, text: &str) -> String {
        let namespace = NamespaceId::from_str(collection).unwrap();
        tauri::async_runtime::block_on(async {
            let state = self._app.state::<AppState>();
            let storage = state.storage.read().await;
            let root = storage
                .publish_extraction(
                    namespace,
                    document_id,
                    insight_lib::core::Extraction {
                        parser: Default::default(),
                        mime: "text/plain".into(),
                        text: text.into(),
                        figures: vec![],
                        diagnostics: Default::default(),
                    },
                )
                .await
                .unwrap();
            storage
                .select_extraction(namespace, document_id, &root)
                .await
                .unwrap();
            root
        })
    }
}

// Storage mutations return before indexing. Wait for the observable catalog
// state, not for a fixed delay or an internal job to have been queued.
fn eventually(read: impl Fn() -> Value, ready: impl Fn(&Value) -> bool) -> Value {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let value = read();
        if ready(&value) {
            return value;
        }
        assert!(
            Instant::now() < deadline,
            "catalog did not converge: {value}"
        );
        std::thread::sleep(Duration::from_millis(20));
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
fn explicit_ocr_preferences_create_a_noncurrent_revision_and_leave_import_defaults_untouched() {
    let boundary = Boundary::new();
    let defaults = boundary.call("get_ocr_settings", json!({})).unwrap();
    assert_eq!(
        defaults["preferences"],
        json!({
            "engine": "automatic", "languages": [], "tessdata": null, "paddle_model": null
        })
    );
    assert!(defaults["tesseract_languages"]
        .as_array()
        .unwrap()
        .contains(&json!("deu")));
    assert!(defaults["paddle_languages"]
        .as_array()
        .unwrap()
        .contains(&json!("jpn")));

    let import_preferences = json!({
        "engine": "tesseract", "languages": ["deu", "eng"], "tessdata": "best", "paddle_model": null,
    });
    boundary
        .call(
            "set_ocr_preferences",
            json!({"preferences": import_preferences}),
        )
        .unwrap();
    let collection = boundary.create_collection("OCR preferences");
    let note = boundary.write_file("note.txt", b"Local research evidence");
    assert_eq!(boundary.import(&collection, &[note])["failed"], json!([]));
    let member = boundary.only_document(&collection);
    let document = member["id"].as_str().unwrap();
    let args = json!({"collectionId": collection, "documentId": document});
    let first = boundary.extraction(&collection, document)["revision"].clone();

    let rerun_preferences = json!({
        "engine": "paddleocr", "languages": ["jpn"], "tessdata": null, "paddle_model": "v5_mobile",
    });
    boundary
        .call(
            "create_extraction",
            json!({
                "collectionId": collection, "documentId": document, "preferences": rerun_preferences,
            }),
        )
        .unwrap();
    let saved = boundary.call("get_ocr_settings", json!({})).unwrap();
    assert_eq!(saved["preferences"], import_preferences);

    let history = boundary.call("get_extraction_history", args).unwrap();
    assert_eq!(history.as_array().unwrap().len(), 2);
    assert_eq!(history[0]["ocr"], rerun_preferences);
    assert_eq!(history[0]["available"], true);
    assert_eq!(history[0]["current"], false);
    assert!(history[0]["created_at"]
        .as_str()
        .unwrap()
        .ends_with("+00:00"));
    assert_eq!(history[1]["revision"], first);
    assert_eq!(history[1]["ocr"], import_preferences);
    assert_eq!(history[1]["current"], true);
    assert_eq!(
        boundary.extraction(&collection, document)["revision"],
        first
    );

    let next = &history[0]["revision"];
    boundary
        .call(
            "select_extraction",
            json!({
                "collectionId": collection, "documentId": document, "revision": next,
            }),
        )
        .unwrap();
    assert_eq!(
        boundary.extraction(&collection, document)["revision"],
        *next
    );
    let original = boundary
        .call(
            "get_document_extraction",
            json!({
                "collectionId": collection, "documentId": document, "revision": first, "ranges": []
            }),
        )
        .unwrap();
    assert_eq!(
        original["revision"], first,
        "previous saved version stays readable"
    );

    let later_collection = boundary.create_collection("Later imports");
    let later_note = boundary.write_file("later.txt", b"More research evidence");
    assert_eq!(
        boundary.import(&later_collection, &[later_note])["failed"],
        json!([])
    );
    let later_member = boundary.only_document(&later_collection);
    let later_history = boundary
        .call(
            "get_extraction_history",
            json!({"collectionId": later_collection, "documentId": later_member["id"]}),
        )
        .unwrap();
    assert_eq!(later_history[0]["ocr"], import_preferences);
    assert_eq!(later_history[0]["current"], true);
}

#[test]
fn reextraction_requires_valid_explicit_ocr_preferences() {
    let boundary = Boundary::new();
    let collection = boundary.create_collection("Invalid OCR recipe");
    let note = boundary.write_file("note.txt", b"Local research evidence");
    assert_eq!(boundary.import(&collection, &[note])["failed"], json!([]));
    let member = boundary.only_document(&collection);
    let args = json!({"collectionId": collection, "documentId": member["id"]});
    let history = boundary
        .call("get_extraction_history", args.clone())
        .unwrap();
    let missing = boundary.call_err("create_extraction", args.clone());
    assert!(missing.as_str().unwrap().contains("preferences"));

    let invalid = boundary.call_err(
        "create_extraction",
        json!({
            "collectionId": collection, "documentId": member["id"],
            "preferences": {
                "engine": "paddleocr", "languages": ["jpn", "eng"],
                "tessdata": null, "paddle_model": "v5_mobile",
            },
        }),
    );
    assert_eq!(invalid["code"], "external_error");
    assert_eq!(
        invalid["message"],
        "PaddleOCR only accepts one recognition language"
    );
    assert_eq!(
        boundary.call("get_extraction_history", args).unwrap(),
        history,
        "rejected requests must not publish or select a revision"
    );
}

#[test]
fn unsupported_ocr_preferences_do_not_replace_saved_settings() {
    let boundary = Boundary::new();
    let invalid = json!({"preferences": {
        "engine": "paddleocr", "languages": ["not-a-language"],
        "tessdata": null, "paddle_model": "v6_medium",
    }});
    assert_eq!(
        boundary.call_err("set_ocr_preferences", invalid)["code"],
        "external_error"
    );
    let settings = boundary.call("get_ocr_settings", json!({})).unwrap();
    assert_eq!(settings["preferences"]["engine"], "automatic");
}

#[test]
fn import_capabilities_report_normalized_extensions() {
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

    assert!(!extensions.is_empty());
    let mut sorted = extensions.clone();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(sorted.len(), extensions.len(), "extensions are unique");
    assert_eq!(sorted, extensions, "extensions are sorted");
    assert!(
        extensions
            .iter()
            .all(|extension| !extension.contains('.') && !extension.is_empty()),
        "extensions carry no dot: {extensions:?}"
    );
    assert_eq!(capabilities, json!({ "extensions": extensions }));
}

#[test]
fn removing_a_joined_collection_only_affects_this_device() {
    let sharer = Boundary::new();
    let joining = Boundary::new();
    let collection = sharer.create_collection("Shared research");
    let invitation = sharer
        .call("share_collection", json!({ "collectionId": collection }))
        .unwrap();
    let joined = joining
        .call("join_collection", json!({ "invitation": invitation }))
        .unwrap();
    assert_eq!(joined, collection);
    assert_eq!(joining.collection_summary(&collection)["id"], collection);

    joining
        .call("remove_collection", json!({ "collectionId": joined }))
        .unwrap();
    assert_eq!(joining.collections(), json!([]));
    assert_eq!(
        sharer.collection_summary(&collection)["name"],
        "Shared research"
    );
}

#[test]
fn collections_report_visible_catalog_counts() {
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
    let collection = created["id"].as_str().unwrap().to_string();

    let collections = boundary
        .call("get_collections", json!({}))
        .expect("get_collections should succeed");
    assert_eq!(collections.as_array().unwrap().len(), 1);
    assert_eq!(collections[0]["id"], collection.as_str());
    assert_eq!(collections[0]["name"], "Election files");
    assert_eq!(collections[0]["document_count"], 0);
    assert!(collections[0]["created_at"].is_string());

    // A successful blank extraction is a member.
    let blank = boundary.import(&collection, &[fixture_path("blank.pdf")]);
    assert_eq!(blank, json!({ "failed": [] }));
    let document = boundary.only_document(&collection);
    assert_eq!(document["status"]["status"], "ready");
    let blank_id = document["id"].as_str().unwrap();

    let other = boundary.create_collection("Other");
    let counts = || boundary.collection_summary(&collection);
    let after_import = counts();
    assert_eq!(
        after_import["document_count"], 1,
        "a blank document is a member"
    );
    assert_eq!(boundary.collection_summary(&other)["document_count"], 0);

    // Trash hides a document from the summary, restore brings it back; neither
    // re-extracts anything.
    boundary
        .call(
            "trash_document",
            json!({ "collectionId": collection, "documentId": blank_id }),
        )
        .expect("trash_document should succeed");
    assert_eq!(counts()["document_count"], 0);

    boundary
        .call(
            "restore_document",
            json!({ "collectionId": collection, "documentId": blank_id }),
        )
        .expect("restore_document should succeed");
    assert_eq!(counts(), after_import);

    // Another extraction is explicit and leaves the document ready.
    boundary
        .call(
            "create_extraction",
            json!({
                "collectionId": collection, "documentId": blank_id,
                "preferences": OcrPreferences::default(),
            }),
        )
        .expect("create_extraction should accept a ready document");
    assert_eq!(
        boundary.only_document(&collection)["status"]["status"],
        "ready"
    );
}

#[test]
fn a_known_member_whose_content_has_not_arrived_is_counted_and_waits() {
    let boundary = Boundary::new();
    let collection = boundary.create_collection("Arriving");
    let path = boundary.write_file("note.txt", "Local bytes.\n".as_bytes());
    assert_eq!(
        boundary.import(&collection, &[path]),
        json!({ "failed": [] })
    );

    // A peer published the key; its record content has not downloaded.
    let arriving_id = "a".repeat(64);
    boundary.add_unknown_member(&collection, &arriving_id, "arriving.txt");

    let page = eventually(
        || boundary.documents(&collection, false, "", 0, 10),
        |page| page["total"] == 2,
    );
    assert_eq!(
        boundary.collection_summary(&collection)["document_count"],
        2,
        "a known document is visible before its record arrives"
    );
    let filtered = boundary.documents(&collection, false, "not", 0, 10);
    assert_eq!(filtered["total"], 1);
    assert_eq!(filtered["documents"][0]["name"], "note.txt");
    assert_eq!(
        boundary.collection_summary(&collection)["document_count"],
        2,
        "filename filtering does not affect sidebar counts"
    );
    let arriving = page["documents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|document| document["id"] == arriving_id.as_str())
        .expect("the waiting document is listed");
    assert_eq!(
        arriving["status"],
        json!({ "status": "waiting_for_content" })
    );
    assert_eq!(arriving["name"], Value::Null, "no name is invented");
    assert_eq!(arriving["membership"], Value::Null, "no state is invented");

    // Opening the original says the content is still coming: that is a
    // document state, not a failed operation.
    let original = boundary.call_err(
        "open_document_original",
        json!({ "collectionId": collection, "documentId": arriving_id, "revision": null }),
    );
    assert_eq!(original["code"], "waiting_for_content");
    assert_eq!(original["document_id"], arriving_id.as_str());

    // An unknown document is not a waiting one.
    let missing = boundary.call_err(
        "open_document_original",
        json!({ "collectionId": collection, "documentId": "0".repeat(64), "revision": null }),
    );
    assert_eq!(missing["code"], "document_not_found");
}

#[test]
fn import_ipc_reports_only_failures_and_retains_them_per_collection() {
    let boundary = Boundary::new();
    let collection = boundary.create_collection("Import outcomes");
    let missing = boundary._data.path().join("missing.txt");

    let report = boundary.import(&collection, std::slice::from_ref(&missing));
    let message = report["failed"][0]["message"]
        .as_str()
        .expect("failure message");
    assert!(!message.is_empty());
    let failure = json!({
        "path": missing.to_string_lossy(), "message": message,
    });
    assert_eq!(report, json!({ "failed": [failure] }));
    assert_eq!(boundary.import_failures(&collection), report["failed"]);

    let other = boundary.create_collection("Other collection");
    assert_eq!(boundary.import_failures(&other), json!([]));
}

#[test]
fn import_ipc_does_not_report_an_unavailable_index_writer_as_a_failure() {
    let boundary = Boundary::new();
    let collection = boundary.create_collection("Stored without search");
    let path = boundary.write_file("note.txt", b"Readable without search.");
    let state = boundary._app.state::<AppState>();
    tauri::async_runtime::block_on(state.index_worker.shutdown()).unwrap();

    assert_eq!(
        boundary.import(&collection, &[path]),
        json!({ "failed": [] })
    );
    let namespace = NamespaceId::from_str(&collection).unwrap();
    let document_id = tauri::async_runtime::block_on(async {
        let heads = state
            .storage
            .read()
            .await
            .document_heads(namespace)
            .await
            .unwrap();
        assert_eq!(heads.len(), 1);
        heads.into_iter().next().unwrap().id
    });
    let content = boundary.extraction(&collection, &document_id);
    assert_eq!(content["markdown"], "Readable without search.\n");
    assert_eq!(boundary.import_failures(&collection), json!([]));
    assert_eq!(
        boundary.documents(&collection, false, "", 0, 10)["total"],
        0
    );
    assert_eq!(
        boundary.collection_summary(&collection)["document_count"],
        0
    );
}

#[test]
fn extraction_returns_complete_canonical_markdown_for_an_exact_root() {
    let boundary = Boundary::new();
    let collection = boundary.create_collection("Reader");
    let path = boundary.write_file(
        "cafe.txt",
        "Préface: the Café agrees.\nAnother CAFÉ said so.\n".as_bytes(),
    );
    assert_eq!(
        boundary.import(&collection, &[path]),
        json!({ "failed": [] })
    );
    let document = boundary.only_document(&collection);
    let document_id = document["id"].as_str().unwrap();
    let current = boundary.extraction(&collection, document_id);
    assert_eq!(current["document_id"], document_id);
    assert_eq!(current["name"], "cafe.txt");
    assert_eq!(current["mime"], "text/plain");
    assert_eq!(current["figures"], json!([]));
    assert!(current.get("parser").is_none());
    let revision = current["revision"].as_str().unwrap();
    assert_eq!(current["current_revision"], revision);
    let markdown = current["markdown"].as_str().unwrap();
    assert_eq!(
        markdown,
        "Préface: the Café agrees. Another CAFÉ said so.\n"
    );

    let ranges: Vec<_> = ["Café", "CAFÉ"]
        .map(|quote| {
            let start = markdown.find(quote).unwrap();
            json!({ "start_byte": start, "end_byte": start + quote.len() })
        })
        .into();
    let new_revision = boundary.publish_evidence(&collection, document_id, "Short replacement.");
    let cited = boundary.call("get_document_extraction", json!({
        "collectionId": collection, "documentId": document_id, "revision": revision, "ranges": ranges,
    })).expect("both ranges belong to the old extraction");
    assert_eq!(cited["revision"], revision);
    assert_eq!(cited["current_revision"], new_revision);
    assert_eq!(cited["markdown"], markdown);

    let wrong = boundary.call_err("get_document_extraction", json!({
        "collectionId": collection, "documentId": document_id, "revision": new_revision, "ranges": ranges,
    }));
    assert_eq!(wrong["code"], "invalid_range");
}

#[test]
fn unavailable_and_out_of_range_reads_are_structured_errors() {
    let boundary = Boundary::new();
    let collection = boundary.create_collection("Unavailable");
    let path = boundary.write_file("unavailable.txt", "éclair\n".as_bytes());
    assert_eq!(
        boundary.import(&collection, &[path]),
        json!({ "failed": [] })
    );
    let document = boundary.only_document(&collection);
    let document_id = document["id"].as_str().unwrap();
    let current = boundary.extraction(&collection, document_id);
    let revision = current["revision"].as_str().unwrap();

    let unavailable = boundary.call_err("get_document_extraction", json!({
        "collectionId": collection, "documentId": document_id, "revision": "not-retained", "ranges": [],
    }));
    assert_eq!(unavailable["code"], "artifact_not_found");
    assert_eq!(unavailable["document_id"], document_id);
    assert_eq!(unavailable["revision"], "not-retained");

    let out_of_range = boundary.call_err(
        "get_document_extraction",
        json!({
            "collectionId": collection, "documentId": document_id, "revision": revision,
            "ranges": [{ "start_byte": 1, "end_byte": 2 }],
        }),
    );
    assert_eq!(out_of_range["code"], "invalid_range");

    let missing = boundary.call_err("get_document_extraction", json!({
        "collectionId": collection, "documentId": "0".repeat(64), "revision": null, "ranges": [],
    }));
    assert_eq!(missing["code"], "document_not_found");
}

#[test]
fn an_unreadable_file_is_refused_at_import_without_a_member() {
    let boundary = Boundary::new();
    let collection = boundary.create_collection("Unreadable");
    let path = boundary.write_file("broken.pdf", b"this is not a document");

    let report = boundary.import(&collection, &[path]);
    let failed = report["failed"].as_array().unwrap();
    assert_eq!(failed.len(), 1);
    assert!(failed[0]["path"].as_str().unwrap().ends_with("broken.pdf"));
    assert!(
        !failed[0]["message"].as_str().unwrap().is_empty(),
        "the refusal names why the file was not imported"
    );

    let page = boundary.documents(&collection, false, "", 0, 10);
    assert_eq!(page["total"], 0, "the refused file is not a member");
    assert_eq!(page["documents"], json!([]));
}

#[test]
fn trash_hides_and_restore_exposes_the_same_evidence() {
    let boundary = Boundary::new();
    let collection = boundary.create_collection("Trash");
    let path = boundary.write_file("trash.txt", "Kept for later.\n".as_bytes());
    assert_eq!(
        boundary.import(&collection, &[path]),
        json!({ "failed": [] })
    );
    let document = boundary.only_document(&collection);
    let document_id = document["id"].as_str().unwrap();
    let extraction = boundary.extraction(&collection, document_id);
    let revision = extraction["revision"].as_str().unwrap().to_string();

    boundary
        .call(
            "trash_document",
            json!({ "collectionId": collection, "documentId": document_id }),
        )
        .expect("trash_document should succeed");

    let active = boundary.documents(&collection, false, "tra", 0, 10);
    assert_eq!(active["total"], 0);
    assert_eq!(active["documents"], json!([]));
    let with_trashed = boundary.documents(&collection, true, "tra", 0, 10);
    assert_eq!(with_trashed["total"], 1);
    assert_eq!(
        with_trashed["documents"][0]["membership"]["state"],
        "trashed"
    );
    assert!(with_trashed["documents"][0]["membership"]["at"].is_string());

    let trashed_read = boundary.call_err(
        "get_document_extraction",
        json!({
            "collectionId": collection, "documentId": document_id, "revision": null, "ranges": [],
        }),
    );
    assert_eq!(trashed_read["code"], "document_not_found");
    let named = boundary.call("get_document_extraction", json!({
        "collectionId": collection, "documentId": document_id, "revision": revision, "ranges": [],
    })).expect("a named extraction is readable in trash even without ranges");
    assert_eq!(named["markdown"], "Kept for later.\n");
    assert_eq!(named["current_revision"], revision.as_str());

    boundary
        .call(
            "restore_document",
            json!({ "collectionId": collection, "documentId": document_id }),
        )
        .expect("restore_document should succeed");

    let active = boundary.documents(&collection, false, "tra", 0, 10);
    assert_eq!(active["total"], 1);
    assert_eq!(active["documents"][0]["id"], document_id);
    assert_eq!(active["documents"][0]["membership"]["state"], "active");
    let restored = boundary.extraction(&collection, document_id);
    assert_eq!(
        restored["revision"],
        revision.as_str(),
        "restoring does not re-extract anything"
    );
}

#[test]
fn document_batch_matching_ids_use_the_catalog_view_and_filename_query() {
    let boundary = Boundary::new();
    let collection = boundary.create_collection("Filename selection");
    let other = boundary.create_collection("Not selected");
    let report = boundary.write_file("Climate report.txt", b"First source.");
    let archive = boundary.write_file("Climate republic.txt", b"Second source.");
    let distractor = boundary.write_file("Notes.txt", b"Climate report keyword in the body only.");
    assert_eq!(
        boundary.import(&collection, &[report.clone(), archive, distractor])["failed"],
        json!([])
    );
    assert_eq!(boundary.import(&other, &[report])["failed"], json!([]));
    let unnamed = "a".repeat(64);
    boundary.add_unknown_member(&collection, &unnamed, "Climate reply.txt");
    let page = boundary.documents(&collection, false, " climate rep. ", 0, 10);
    assert_eq!(page["total"], 2);
    let first = &page["documents"][0]["id"];
    let second = &page["documents"][1]["id"];
    boundary
        .call(
            "trash_document",
            json!({"collectionId": collection, "documentId": second}),
        )
        .unwrap();

    let matches =
        |include_trashed, query| {
            boundary.call("get_matching_document_ids", json!({
        "collectionId": collection, "includeTrashed": include_trashed, "query": query,
    })).unwrap()
        };
    assert_eq!(matches(false, " climate rep. "), json!([first]));
    let ids = matches(true, r#""climate" -rep"#);
    assert_eq!(ids.as_array().unwrap().len(), 2);
    assert!(ids.as_array().unwrap().contains(first));
    assert!(ids.as_array().unwrap().contains(second));
    let visible = matches(false, " ");
    assert_eq!(visible.as_array().unwrap().len(), 3);
    assert!(visible.as_array().unwrap().contains(&json!(unnamed)));
    assert_eq!(matches(true, "--- ..."), json!([]));
}

#[test]
fn document_batch_trash_rechecks_membership_after_preview() {
    let boundary = Boundary::new();
    let collection = boundary.create_collection("Trash selection");
    let note = boundary.write_file("Note.txt", b"Retained evidence.");
    assert_eq!(boundary.import(&collection, &[note])["failed"], json!([]));
    let member = boundary.only_document(&collection);
    let id = member["id"].as_str().unwrap();
    let revision = boundary.extraction(&collection, id)["revision"].clone();
    let remote = "1".repeat(64);
    let no_original = "2".repeat(64);
    let unreadable = "3".repeat(64);
    let missing = "4".repeat(64);
    boundary.write_membership(&collection, &remote, "Peer note.txt", Membership::Active);
    boundary.write_membership(
        &collection,
        &no_original,
        "Original unavailable.txt",
        Membership::Active,
    );
    boundary.add_unknown_member(&collection, &unreadable, "Missing membership.txt");

    let ids = json!([id, id, remote, no_original, unreadable, missing]);
    assert_eq!(
        boundary
            .call(
                "preview_document_batch",
                json!({
                    "collectionId": collection, "documentIds": ids, "action": "trash",
                })
            )
            .unwrap(),
        json!({"selected": 5, "eligible": 3})
    );

    let stamp = "2025-01-01T00:00:00Z";
    boundary.write_membership(
        &collection,
        &remote,
        "Peer note.txt",
        Membership::Trashed {
            by: boundary.author(),
            at: stamp.into(),
        },
    );
    assert_eq!(
        boundary.documents(&collection, false, "peer note", 0, 10)["total"],
        1,
        "catalog still has the old state"
    );
    let report = boundary
        .call(
            "trash_documents",
            json!({"collectionId": collection, "documentIds": ids}),
        )
        .unwrap();
    assert_eq!(report, json!({"completed": 2, "skipped": 3, "failed": 0}));
    let peer = boundary
        .call(
            "get_document",
            json!({"collectionId": collection, "documentId": remote}),
        )
        .unwrap();
    assert_eq!(
        peer["membership"]["at"], stamp,
        "do not rewrite the winning trash record"
    );
    assert_eq!(
        boundary.documents(&collection, false, "note.txt", 0, 10)["total"],
        1,
        "only the stale peer row remains"
    );
    assert_eq!(
        boundary.documents(&collection, false, "original unavailable", 0, 10)["total"],
        0
    );
    let retained = boundary
        .call(
            "get_document_extraction",
            json!({
                "collectionId": collection, "documentId": id, "revision": revision, "ranges": [],
            }),
        )
        .unwrap();
    assert_eq!(retained["markdown"], "Retained evidence.\n");
}

#[test]
fn document_batch_reextraction_uses_local_originals_and_reports_partial_success() {
    let boundary = Boundary::new();
    let collection = boundary.create_collection("Re-extract selection");
    let note = boundary.write_file("Selected.txt", b"Selected evidence.");
    assert_eq!(boundary.import(&collection, &[note])["failed"], json!([]));
    let member = boundary.only_document(&collection);
    let selected_id = member["id"].as_str().unwrap();
    let original_selection = boundary.extraction(&collection, selected_id)["revision"].clone();
    let pending =
        boundary.original_member(&collection, "Pending.txt", b"Original without extraction.");
    let broken = boundary.original_member(&collection, "Broken.pdf", b"Not a PDF.");
    let remote = boundary.original_member(&collection, "Peer.txt", b"Peer source.");
    let unavailable = "5".repeat(64);
    boundary.write_membership(
        &collection,
        &unavailable,
        "Missing original.txt",
        Membership::Active,
    );

    let history = |id: &str| {
        boundary
            .call(
                "get_extraction_history",
                json!({
                    "collectionId": collection, "documentId": id,
                }),
            )
            .unwrap()
    };
    assert_eq!(history(&pending.document_id), json!([]));
    let ids = json!([
        selected_id,
        &pending.document_id,
        &broken.document_id,
        &remote.document_id,
        unavailable,
        &pending.document_id
    ]);
    assert_eq!(
        boundary
            .call(
                "preview_document_batch",
                json!({
                    "collectionId": collection, "documentIds": ids, "action": "reextract",
                })
            )
            .unwrap(),
        json!({"selected": 5, "eligible": 4})
    );
    boundary.write_membership(
        &collection,
        &remote.document_id,
        "Peer.txt",
        Membership::Trashed {
            by: boundary.author(),
            at: "2025-01-01T00:00:00Z".into(),
        },
    );
    let defaults = boundary.call("get_ocr_settings", json!({})).unwrap();
    let preferences = json!({
        "engine": "tesseract", "languages": ["deu"], "tessdata": "best", "paddle_model": null,
    });
    assert_eq!(
        boundary
            .call(
                "reextract_documents",
                json!({
                    "collectionId": collection, "documentIds": ids, "preferences": preferences,
                })
            )
            .unwrap(),
        json!({"completed": 2, "skipped": 2, "failed": 1})
    );

    let pending_history = history(&pending.document_id);
    assert_eq!(
        pending_history.as_array().unwrap().len(),
        1,
        "duplicates run once"
    );
    assert_eq!(
        pending_history[0]["current"], false,
        "no new default for a source without one"
    );
    assert_eq!(pending_history[0]["ocr"], preferences);
    let selected_history = history(selected_id);
    assert_eq!(selected_history.as_array().unwrap().len(), 2);
    assert_eq!(selected_history[0]["ocr"], preferences);
    assert_eq!(
        boundary.extraction(&collection, selected_id)["revision"],
        original_selection
    );
    assert_eq!(
        boundary.call("get_ocr_settings", json!({})).unwrap(),
        defaults
    );
    assert_eq!(history(&broken.document_id), json!([]));
    assert_eq!(history(&remote.document_id), json!([]));
}

#[test]
fn listing_pages_are_bounded() {
    let boundary = Boundary::new();
    let collection = boundary.create_collection("Paging");
    let path = boundary.write_file("one.txt", "One.\n".as_bytes());
    boundary.import(&collection, &[path]);

    let empty = eventually(
        || boundary.documents(&collection, false, "", 0, 0),
        |page| page["total"] == 1,
    );
    assert_eq!(empty["total"], 1);
    assert_eq!(empty["documents"], json!([]));

    let beyond = boundary.documents(&collection, false, "", usize::MAX, 10);
    assert_eq!(beyond["total"], 1);
    assert_eq!(beyond["offset"], 0);
    assert_eq!(beyond["documents"][0]["name"], "one.txt");
}

#[test]
fn listing_window_tracks_an_anchor_across_catalog_versions() {
    let boundary = Boundary::new();
    let collection = boundary.create_collection("Anchored listing");
    let window = |anchor: Option<&str>, query: &str, include_trashed: bool, offset: usize| {
        boundary
            .call(
                "get_documents",
                json!({
                    "collectionId": collection, "includeTrashed": include_trashed,
                    "query": query, "offset": offset, "limit": 2, "anchorDocumentId": anchor,
                }),
            )
            .unwrap()
    };
    let version = |page: &Value| page["version"].as_str().unwrap().parse::<usize>().unwrap();

    let empty = window(None, "", false, usize::MAX);
    assert_eq!(empty["offset"], 0);
    assert_eq!(empty["total"], 0);
    assert_eq!(empty["documents"], json!([]));

    let bravo = boundary.write_file("Bravo.txt", b"Second source.");
    let charlie = boundary.write_file("Charlie.txt", b"Third source.");
    assert_eq!(
        boundary.import(&collection, &[charlie, bravo])["failed"],
        json!([])
    );
    let initial = eventually(|| window(None, "", false, 0), |page| page["total"] == 2);
    assert!(version(&initial) > version(&empty));
    assert_eq!(initial["documents"][0]["name"], "Bravo.txt");
    assert_eq!(initial["documents"][1]["name"], "Charlie.txt");
    let anchor = initial["documents"][0]["id"].as_str().unwrap();
    let anchored = window(Some(anchor), "", false, 1);
    assert_eq!(anchored["offset"], 0);
    assert_eq!(anchored["documents"][0]["id"], anchor);

    let alpha = boundary.write_file("Alpha.txt", b"First source.");
    assert_eq!(boundary.import(&collection, &[alpha])["failed"], json!([]));
    let moved = eventually(
        || window(Some(anchor), "", false, 0),
        |page| page["total"] == 3,
    );
    assert!(version(&moved) > version(&anchored));
    assert_eq!(moved["offset"], 1);
    assert_eq!(moved["documents"][0]["id"], anchor);
    assert_eq!(moved["documents"][1]["name"], "Charlie.txt");

    let missing = window(Some("missing"), "", false, usize::MAX);
    assert_eq!(missing["offset"], 2);
    assert_eq!(missing["documents"].as_array().unwrap().len(), 1);
    assert_eq!(missing["documents"][0]["name"], "Charlie.txt");
    let filtered = window(Some(anchor), "Charlie", false, usize::MAX);
    assert_eq!(filtered["offset"], 0);
    assert_eq!(filtered["total"], 1);
    assert_eq!(filtered["documents"][0]["name"], "Charlie.txt");

    boundary
        .call(
            "trash_document",
            json!({"collectionId": collection, "documentId": anchor}),
        )
        .unwrap();
    let active = window(Some(anchor), "", false, 0);
    assert_eq!(active["offset"], 0);
    assert_eq!(active["total"], 2);
    assert_eq!(active["documents"][0]["name"], "Alpha.txt");
    let with_trash = window(Some(anchor), "", true, 0);
    assert_eq!(with_trash["offset"], 1);
    assert_eq!(with_trash["total"], 3);
    assert_eq!(with_trash["documents"][0]["id"], anchor);
}

#[test]
fn orphaned_catalog_rows_do_not_expose_a_removed_collection() {
    let boundary = Boundary::new();
    let collection = boundary.create_collection("Removed");
    let path = boundary.write_file("note.txt", b"Stored before removal.");
    assert_eq!(
        boundary.import(&collection, &[path]),
        json!({ "failed": [] })
    );
    boundary.only_document(&collection);

    // Simulate namespace removal with unsuccessful index cleanup.
    let state = boundary._app.state::<AppState>();
    let namespace = NamespaceId::from_str(&collection).unwrap();
    tauri::async_runtime::block_on(async {
        state.pipeline.unwatch(&namespace).await.unwrap();
        state
            .storage
            .read()
            .await
            .remove_collection(namespace)
            .await
            .unwrap();
    });

    let error = boundary.call_err(
        "get_documents",
        json!({
            "collectionId": collection, "includeTrashed": true,
            "query": "", "offset": 0, "limit": 10,
        }),
    );
    assert_eq!(error["code"], "collection_not_found");
    for (command, args) in [
        (
            "get_matching_document_ids",
            json!({"collectionId": collection, "includeTrashed": true, "query": ""}),
        ),
        (
            "preview_document_batch",
            json!({"collectionId": collection, "documentIds": [], "action": "trash"}),
        ),
        (
            "trash_documents",
            json!({"collectionId": collection, "documentIds": []}),
        ),
        (
            "reextract_documents",
            json!({"collectionId": collection, "documentIds": [], "preferences": OcrPreferences::default()}),
        ),
    ] {
        assert_eq!(
            boundary.call_err(command, args)["code"],
            "collection_not_found",
            "{command}"
        );
    }
    assert_eq!(boundary.collections(), json!([]));
}

#[test]
fn figures_are_binary_responses() {
    let boundary = Boundary::new();
    let collection = boundary.create_collection("Figures");
    assert_eq!(
        boundary.import(&collection, &[fixture_path("resource.pdf")]),
        json!({ "failed": [] })
    );
    let document = boundary.only_document(&collection);
    let document_id = document["id"].as_str().unwrap();
    let extraction = boundary.extraction(&collection, document_id);
    let figures = extraction["figures"].as_array().unwrap();
    assert_eq!(figures.len(), 1);
    assert_eq!(figures[0]["occurrence"], 0);
    assert_eq!(figures[0]["mime"], "image/jpeg");
    let revision = extraction["revision"].as_str().unwrap().to_string();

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
    assert!(
        !bytes.is_empty(),
        "the figure is served as a binary response"
    );

    let unavailable_figure = boundary.call_err(
        "get_document_figure",
        json!({
            "collectionId": collection,
            "documentId": document_id,
            "revision": "not-the-current-revision",
            "occurrence": 0,
        }),
    );
    assert_eq!(unavailable_figure["code"], "artifact_not_found");

    let out_of_range = boundary.call_err(
        "get_document_figure",
        json!({
            "collectionId": collection,
            "documentId": document_id,
            "revision": revision,
            "occurrence": 1,
        }),
    );
    assert_eq!(out_of_range["code"], "invalid_range");
}
