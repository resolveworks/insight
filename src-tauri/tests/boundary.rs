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
use insight_lib::core::storage::{membership_key, FileRecord, Membership};
use insight_lib::core::{AppEvent, AppState, Config};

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
        config.ensure_dirs().unwrap();

        let (state, events) =
            tauri::async_runtime::block_on(AppState::new(config)).expect("state should open");

        let app = mock_builder()
            .invoke_handler(tauri::generate_handler![
                commands::collections::get_collections,
                commands::collections::create_collection,
                commands::collections::share_collection,
                commands::collections::join_collection,
                commands::collections::remove_collection,
                commands::files::get_files,
                commands::files::get_matching_file_ids,
                commands::files::trash_files,
                commands::files::restore_files,
                commands::files::reextract_files,
                commands::files::get_file,
                commands::files::get_file_extraction,
                commands::files::get_file_figure,
                commands::files::start_import,
                commands::files::get_import_failures,
                commands::files::trash_file,
                commands::files::restore_file,
                commands::files::get_pipeline_progress,
                commands::files::get_extraction_history,
                commands::files::select_extraction,
                commands::ocr::get_ocr_settings,
                commands::ocr::set_ocr_preferences,
                commands::providers::model_protocol,
                commands::providers::configure_provider,
                commands::providers::get_provider_status,
                commands::providers::disable_provider,
                commands::updates::check_for_update,
                commands::updates::install_update,
                commands::files::open_file_original,
            ])
            .build(mock_context(noop_assets()))
            .expect("mock app should build");
        app.manage(state);
        app.manage(commands::updates::PendingUpdate::default());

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

    /// Import files and wait for the request to finish.
    fn import(&self, collection: &str, paths: &[PathBuf]) {
        self.invoke(
            "start_import",
            json!({
                "collectionId": collection,
                "paths": paths.iter().map(|path| path.display().to_string()).collect::<Vec<_>>(),
            }),
        )
        .expect("start_import should succeed");
    }

    fn files(
        &self,
        collection: &str,
        trashed: bool,
        query: &str,
        offset: usize,
        limit: usize,
    ) -> Value {
        self.call(
            "get_files",
            json!({
                "collectionId": collection, "trashed": trashed,
                "query": query, "offset": offset, "limit": limit,
            }),
        )
        .expect("get_files should succeed")
    }

    /// Read the only active file after asynchronous indexing makes it visible.
    fn only_file(&self, collection: &str) -> Value {
        let page = eventually(
            || self.files(collection, false, "", 0, 10),
            |page| page["total"] == 1,
        );
        page["files"][0].clone()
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
            let storage = &state.storage;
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
        let state = self._app.state::<AppState>();
        tauri::async_runtime::block_on(state.storage.docs().author_default()).unwrap()
    }

    /// Write a membership independently of Insight's commands under a second
    /// author, as a peer would. The watcher updates the catalog asynchronously.
    fn write_membership(&self, collection: &str, id: &str, name: &str, membership: Membership) {
        let doc = self.collection_doc(collection);
        let state = self._app.state::<AppState>();
        tauri::async_runtime::block_on(async {
            let author = state.storage.docs().author_create().await.unwrap();
            let body = serde_json::to_vec(&FileRecord {
                name: name.into(),
                imported_by: author,
                imported_at: "2024-01-01T00:00:00Z".into(),
                membership,
            })
            .unwrap();
            doc.set_bytes(author, membership_key(id).into_bytes(), body)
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
                .prepare_import(namespace, &path)
                .await
                .unwrap()
        });
        self.write_membership(collection, &prepared.file_id, name, Membership::Active);
        prepared
    }

    /// Publish a durable membership entry for a file whose record content
    /// has not downloaded, as a peer's entry looks before its bytes arrive.
    fn add_unknown_member(&self, collection: &str, file_id: &str) {
        let doc = self.collection_doc(collection);
        let author = self.author();
        tauri::async_runtime::block_on(async move {
            doc.set_hash(author, membership_key(file_id), [0x42; 32].into(), 128)
                .await
                .expect("publishing the membership entry should succeed");
            doc.close()
                .await
                .expect("closing the replica should succeed");
        });
    }

    fn extraction(&self, collection: &str, file_id: &str) -> Value {
        self.call(
            "get_file_extraction",
            json!({
                "collectionId": collection, "fileId": file_id, "revision": null, "ranges": [],
            }),
        )
        .expect("the current extraction should be readable")
    }

    fn publish_evidence(&self, collection: &str, file_id: &str, text: &str) -> String {
        let namespace = NamespaceId::from_str(collection).unwrap();
        tauri::async_runtime::block_on(async {
            let state = self._app.state::<AppState>();
            let storage = &state.storage;
            let root = storage
                .publish_extraction(
                    namespace,
                    file_id,
                    insight_lib::core::Extraction {
                        parser: Default::default(),
                        mime: "text/plain".into(),
                        text: text.into(),
                        resources: vec![],
                        diagnostics: Default::default(),
                    },
                )
                .await
                .unwrap();
            storage
                .select_extraction(namespace, file_id, &root)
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
fn saved_key_stays_private_and_only_follows_a_model_edit_on_the_same_route() {
    let app = Boundary::new();
    let mut args = json!({
        "provider": {
            "vendor": "openai", "protocol": null, "model": "gpt-4o",
            "api_key": "secret", "base_url": "https://gateway.example:8443/v1"
        },
        "keepApiKey": false
    });
    app.call("configure_provider", args.clone()).unwrap();
    args["provider"]["model"] = json!("private/deployment:2");
    args["provider"]["api_key"] = Value::Null;
    args["keepApiKey"] = json!(true);
    app.call("configure_provider", args.clone()).unwrap();
    let status = || app.call("get_provider_status", json!({})).unwrap();
    let saved = status();
    assert_eq!(saved["model"], "private/deployment:2");
    assert_eq!(saved["base_url"], "https://gateway.example:8443/v1");
    assert_eq!(saved["has_api_key"], true);
    assert!(!saved.to_string().contains("secret"));
    for (field, value) in [
        ("vendor", json!("ollama")),
        ("base_url", Value::Null),
        ("protocol", json!("openai")),
    ] {
        let mut changed = args.clone();
        changed["provider"][field] = value;
        let error = app.call_err("configure_provider", changed);
        assert_eq!(error["code"], "external_error");
        assert_eq!(status(), saved);
    }
    app.call("disable_provider", json!({})).unwrap();
    assert!(status().is_null());
}

#[test]
fn automatic_protocol_matches_key_retention_for_dated_models() {
    let app = Boundary::new();
    let protocol = |model: &str| {
        app.call(
            "model_protocol",
            json!({"vendor":"opencode", "model": model}),
        )
        .unwrap()
    };
    let snapshot = "claude-sonnet-4-6-20260101";
    assert_eq!(protocol(snapshot), protocol("claude-sonnet-4-6"));
    assert_ne!(protocol(snapshot), protocol("gpt-5"));
    let mut args = json!({
        "provider": {"vendor": "opencode", "model": snapshot, "api_key": "secret"},
        "keepApiKey": false
    });
    app.call("configure_provider", args.clone()).unwrap();
    args["keepApiKey"] = json!(true);
    args["provider"]["api_key"] = Value::Null;
    args["provider"]["model"] = json!("claude-sonnet-4-6");
    app.call("configure_provider", args.clone()).unwrap();
    args["provider"]["model"] = json!("gpt-5");
    let error = app.call_err("configure_provider", args);
    assert_eq!(
        error["message"],
        "Enter the API key for the new provider or endpoint."
    );
}

#[test]
fn development_builds_offer_no_update_and_cannot_install_one() {
    let boundary = Boundary::new();
    assert!(boundary
        .call("check_for_update", json!({}))
        .unwrap()
        .is_null());
    let error = boundary.call_err("install_update", json!({"version": "1.0.0"}));
    assert_eq!(error["code"], "external_error");
}

#[test]
fn reextraction_changes_the_main_extraction_but_not_import_defaults() {
    let boundary = Boundary::new();
    let defaults = boundary.call("get_ocr_settings", json!({})).unwrap();
    assert_eq!(
        defaults["preferences"],
        json!({
            "engine": "automatic", "languages": [], "tessdata": null, "paddle_model": null,
            "detect_page_orientation": false,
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
        "detect_page_orientation": true,
    });
    boundary
        .call(
            "set_ocr_preferences",
            json!({"preferences": import_preferences}),
        )
        .unwrap();
    let collection = boundary.create_collection("OCR preferences");
    let note = boundary.write_file("note.txt", b"Local research evidence");
    boundary.import(&collection, &[note]);
    let member = boundary.only_file(&collection);
    let file = member["id"].as_str().unwrap();
    let args = json!({"collectionId": collection, "fileId": file});
    let first = boundary.extraction(&collection, file)["revision"].clone();

    let rerun_preferences = json!({
        "engine": "paddleocr", "languages": ["jpn"], "tessdata": null, "paddle_model": "v5_mobile",
        "detect_page_orientation": false,
    });
    let revision = boundary
        .call(
            "reextract_files",
            json!({
                "collectionId": collection, "fileIds": [file], "preferences": rerun_preferences,
            }),
        )
        .unwrap();
    let saved = boundary.call("get_ocr_settings", json!({})).unwrap();
    assert_eq!(saved["preferences"], import_preferences);

    let history = boundary.call("get_extraction_history", args).unwrap();
    assert_eq!(history.as_array().unwrap().len(), 2);
    assert_eq!(history[0]["revision"], revision);
    assert_eq!(history[0]["ocr"], rerun_preferences);
    assert_eq!(history[0]["available"], true);
    assert_eq!(history[0]["current"], true);
    assert!(history[0]["created_at"]
        .as_str()
        .unwrap()
        .ends_with("+00:00"));
    assert_eq!(history[1]["revision"], first);
    assert_eq!(history[1]["ocr"], import_preferences);
    assert_eq!(history[1]["current"], false);
    assert_eq!(boundary.extraction(&collection, file)["revision"], revision);
    let original = boundary
        .call(
            "get_file_extraction",
            json!({
                "collectionId": collection, "fileId": file, "revision": first, "ranges": []
            }),
        )
        .unwrap();
    assert_eq!(
        original["revision"], first,
        "previous saved version stays readable"
    );

    boundary
        .call(
            "select_extraction",
            json!({
                "collectionId": collection, "fileId": file, "revision": first,
            }),
        )
        .unwrap();
    assert_eq!(boundary.extraction(&collection, file)["revision"], first);
    let later_collection = boundary.create_collection("Later imports");
    let later_note = boundary.write_file("later.txt", b"More research evidence");
    boundary.import(&later_collection, &[later_note]);
    let later_member = boundary.only_file(&later_collection);
    let later_history = boundary
        .call(
            "get_extraction_history",
            json!({"collectionId": later_collection, "fileId": later_member["id"]}),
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
    boundary.import(&collection, &[note]);
    let member = boundary.only_file(&collection);
    let args = json!({"collectionId": collection, "fileId": member["id"]});
    let history = boundary
        .call("get_extraction_history", args.clone())
        .unwrap();
    let missing = boundary.call_err(
        "reextract_files",
        json!({"collectionId": collection, "fileIds": [member["id"]]}),
    );
    assert!(missing.as_str().unwrap().contains("preferences"));

    let invalid = boundary.call_err(
        "reextract_files",
        json!({
            "collectionId": collection, "fileIds": [member["id"]],
            "preferences": {
                "engine": "paddleocr", "languages": ["jpn", "eng"],
                "tessdata": null, "paddle_model": "v5_mobile",
                "detect_page_orientation": false,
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
        "detect_page_orientation": false,
    }});
    assert_eq!(
        boundary.call_err("set_ocr_preferences", invalid)["code"],
        "external_error"
    );
    let settings = boundary.call("get_ocr_settings", json!({})).unwrap();
    assert_eq!(settings["preferences"]["engine"], "automatic");
}

#[test]
fn folder_import_flattens_multiple_trees_without_filtering_extensions() {
    let boundary = Boundary::new();
    let collection = boundary.create_collection("Folder import");
    let source = tempfile::tempdir().unwrap();
    let first = source.path().join("First");
    let nested = first.join("Notes/April");
    let second = source.path().join("Second");
    std::fs::create_dir_all(&nested).unwrap();
    std::fs::create_dir(&second).unwrap();
    std::fs::write(first.join("report.txt"), b"First report").unwrap();
    std::fs::write(nested.join("report.txt"), b"Different report").unwrap();
    std::fs::write(second.join("notes.TXT"), b"Field notes").unwrap();
    std::fs::write(nested.join("memo"), b"Notes without an extension").unwrap();
    let unreadable = nested.join("broken.unknown");
    std::fs::write(&unreadable, b"%PDF-1.7\ninvalid").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&first, nested.join("loop")).unwrap();

    boundary.import(&collection, &[first, second]);
    let failures = boundary.import_failures(&collection);
    assert_eq!(failures.as_array().unwrap().len(), 1, "{failures}");
    assert_eq!(failures[0]["path"], unreadable.to_str().unwrap());
    let page = eventually(
        || boundary.files(&collection, false, "", 0, 10),
        |page| page["total"] == 4,
    );
    let names: Vec<_> = page["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|file| file["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["memo", "notes.TXT", "report.txt", "report.txt"]);
}

#[test]
fn folder_import_reports_empty_folders() {
    let boundary = Boundary::new();
    let collection = boundary.create_collection("Empty folder");
    let folder = tempfile::tempdir().unwrap();
    let error = boundary.call_err(
        "start_import",
        json!({ "collectionId": collection, "paths": [folder.path()] }),
    );
    assert_eq!(error["message"], "No files found in the selected folders.");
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
    assert_eq!(created["file_count"], 0);
    let collection = created["id"].as_str().unwrap().to_string();

    let collections = boundary
        .call("get_collections", json!({}))
        .expect("get_collections should succeed");
    assert_eq!(collections.as_array().unwrap().len(), 1);
    assert_eq!(collections[0]["id"], collection.as_str());
    assert_eq!(collections[0]["name"], "Election files");
    assert_eq!(collections[0]["file_count"], 0);
    assert!(collections[0]["created_at"].is_string());

    // A successful blank extraction is a member.
    boundary.import(&collection, &[fixture_path("blank.pdf")]);
    let file = boundary.only_file(&collection);
    assert_eq!(file["status"]["status"], "selected");
    let blank_id = file["id"].as_str().unwrap();

    let other = boundary.create_collection("Other");
    let counts = || boundary.collection_summary(&collection);
    let after_import = counts();
    assert_eq!(after_import["file_count"], 1, "a blank file is a member");
    assert_eq!(boundary.collection_summary(&other)["file_count"], 0);

    // Trash hides a file from the summary, restore brings it back; neither
    // re-extracts anything.
    boundary
        .call(
            "trash_file",
            json!({ "collectionId": collection, "fileId": blank_id }),
        )
        .expect("trash_file should succeed");
    assert_eq!(counts()["file_count"], 0);

    boundary
        .call(
            "restore_file",
            json!({ "collectionId": collection, "fileId": blank_id }),
        )
        .expect("restore_file should succeed");
    assert_eq!(counts(), after_import);

    // Another extraction is explicit and leaves the file ready.
    boundary
        .call(
            "reextract_files",
            json!({
                "collectionId": collection, "fileIds": [blank_id],
                "preferences": OcrPreferences::default(),
            }),
        )
        .expect("reextract_files should accept a ready file");
    assert_eq!(
        boundary.only_file(&collection)["status"]["status"],
        "selected"
    );
}

#[test]
fn a_known_member_whose_content_has_not_arrived_is_counted_and_waits() {
    let boundary = Boundary::new();
    let collection = boundary.create_collection("Arriving");
    let path = boundary.write_file("note.txt", "Local bytes.\n".as_bytes());
    boundary.import(&collection, &[path]);

    // A peer published the key; its record content has not downloaded.
    let arriving_id = "a".repeat(64);
    boundary.add_unknown_member(&collection, &arriving_id);

    let page = eventually(
        || boundary.files(&collection, false, "", 0, 10),
        |page| page["total"] == 2,
    );
    assert_eq!(
        boundary.collection_summary(&collection)["file_count"],
        2,
        "a known file is visible before its record arrives"
    );
    let filtered = boundary.files(&collection, false, "not", 0, 10);
    assert_eq!(filtered["total"], 1);
    assert_eq!(filtered["files"][0]["name"], "note.txt");
    assert_eq!(
        boundary.collection_summary(&collection)["file_count"],
        2,
        "filename filtering does not affect sidebar counts"
    );
    let arriving = page["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|file| file["id"] == arriving_id.as_str())
        .expect("the waiting file is listed");
    assert_eq!(
        arriving["status"],
        json!({ "status": "waiting_for_content" })
    );
    assert_eq!(arriving["name"], Value::Null, "no name is invented");
    assert_eq!(arriving["membership"], Value::Null, "no state is invented");
    let trash = boundary.files(&collection, true, "", 0, 10);
    assert_eq!(trash["total"], 0);
    assert_eq!(trash["files"], json!([]));

    let metadata = boundary.call_err(
        "get_file",
        json!({ "collectionId": collection, "fileId": arriving_id }),
    );
    assert_eq!(metadata["code"], "waiting_for_content");
    assert_eq!(metadata["file_id"], arriving_id.as_str());

    // Opening the original says the content is still coming: that is a
    // file state, not a failed operation.
    let original = boundary.call_err(
        "open_file_original",
        json!({ "collectionId": collection, "fileId": arriving_id, "revision": null }),
    );
    assert_eq!(original["code"], "waiting_for_content");
    assert_eq!(original["file_id"], arriving_id.as_str());

    // An unknown file is not a waiting one.
    let missing = boundary.call_err(
        "get_file",
        json!({ "collectionId": collection, "fileId": "0".repeat(64) }),
    );
    assert_eq!(missing["code"], "file_not_found");
    let missing = boundary.call_err(
        "open_file_original",
        json!({ "collectionId": collection, "fileId": "0".repeat(64), "revision": null }),
    );
    assert_eq!(missing["code"], "file_not_found");
}

#[test]
fn open_original_rejects_a_peer_path_in_place_of_a_filename() {
    let boundary = Boundary::new();
    let collection = boundary.create_collection("Shared files");
    let original = boundary.original_member(&collection, "note.txt", b"Field notes");
    boundary.write_membership(
        &collection,
        &original.file_id,
        "folder/note.txt",
        Membership::Active,
    );
    let error = boundary.call_err(
        "open_file_original",
        json!({ "collectionId": collection, "fileId": original.file_id, "revision": null }),
    );
    assert_eq!(error["message"], "Invalid original filename");
}

#[test]
fn import_ipc_retains_file_failures_only_in_their_collection() {
    let boundary = Boundary::new();
    let collection = boundary.create_collection("Unreadable");
    let broken = boundary.write_file("broken.pdf", b"this is not a file");
    boundary.import(&collection, std::slice::from_ref(&broken));

    let failures = boundary.import_failures(&collection);
    let failed = failures.as_array().unwrap();
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0]["path"], broken.to_str().unwrap());
    assert!(!failed[0]["message"].as_str().unwrap().is_empty());
    assert_eq!(boundary.files(&collection, false, "", 0, 10)["total"], 0);

    let other = boundary.create_collection("Other collection");
    assert_eq!(boundary.import_failures(&other), json!([]));
}

#[test]
fn import_ipc_rejects_invalid_saved_ocr_preferences_without_file_failures() {
    let boundary = Boundary::new();
    let collection = boundary.create_collection("Invalid import preferences");
    // Arrange invalid persisted settings without going through the validated save command.
    boundary.write_file(
        "settings.json",
        br#"{"ocr":{"engine":"paddleocr","languages":["jpn","eng"],"detect_page_orientation":false}}"#,
    );
    boundary.import(&collection, &[]);

    let note = boundary.write_file("note.txt", b"Local research evidence");
    let error = boundary.call_err(
        "start_import",
        json!({ "collectionId": collection, "paths": [note.to_string_lossy()] }),
    );
    assert_eq!(error["code"], "external_error");
    let message = error["message"].as_str().expect("import error message");
    assert!(message.starts_with("Could not start import:"), "{message}");
    assert!(
        message.contains("PaddleOCR only accepts one recognition language"),
        "{message}"
    );
    assert_eq!(boundary.import_failures(&collection), json!([]));
}

#[test]
fn extraction_returns_complete_canonical_markdown_for_an_exact_root() {
    let boundary = Boundary::new();
    let collection = boundary.create_collection("Reader");
    let path = boundary.write_file(
        "cafe.txt",
        "Préface: the Café agrees.\nAnother CAFÉ said so.\n".as_bytes(),
    );
    boundary.import(&collection, &[path]);
    let file = boundary.only_file(&collection);
    let file_id = file["id"].as_str().unwrap();
    let current = boundary.extraction(&collection, file_id);
    assert_eq!(current["file_id"], file_id);
    let args = json!({ "collectionId": collection, "fileId": file_id });
    let metadata = boundary.call("get_file", args.clone()).unwrap();
    assert_eq!(metadata["name"], "cafe.txt");
    assert_eq!(metadata["membership"]["state"], "active");
    assert_eq!(metadata["imported_by"], file["imported_by"]);
    assert_eq!(metadata["imported_at"], file["imported_at"]);
    assert_eq!(current["file"], metadata);
    assert_eq!(current["figures"], json!([]));
    assert!(current.get("parser").is_none());
    let revision = current["revision"].as_str().unwrap();
    assert_eq!(current["current_revision"], revision);
    let history = boundary.call("get_extraction_history", args).unwrap();
    assert_eq!(history[0]["revision"], revision);
    assert!(current["created_at"].is_string());
    assert_eq!(current["created_at"], history[0]["created_at"]);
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
    let new_revision = boundary.publish_evidence(&collection, file_id, "Short replacement.");
    let cited = boundary.call("get_file_extraction", json!({
        "collectionId": collection, "fileId": file_id, "revision": revision, "ranges": ranges,
    })).expect("both ranges belong to the old extraction");
    assert_eq!(cited["revision"], revision);
    assert_eq!(cited["current_revision"], new_revision);
    assert_eq!(cited["created_at"], current["created_at"]);
    assert_eq!(cited["markdown"], markdown);

    let wrong = boundary.call_err("get_file_extraction", json!({
        "collectionId": collection, "fileId": file_id, "revision": new_revision, "ranges": ranges,
    }));
    assert_eq!(wrong["code"], "invalid_range");
}

#[test]
fn unavailable_and_out_of_range_reads_are_structured_errors() {
    let boundary = Boundary::new();
    let collection = boundary.create_collection("Unavailable");
    let path = boundary.write_file("unavailable.txt", "éclair\n".as_bytes());
    boundary.import(&collection, &[path]);
    let file = boundary.only_file(&collection);
    let file_id = file["id"].as_str().unwrap();
    let current = boundary.extraction(&collection, file_id);
    let revision = current["revision"].as_str().unwrap();

    let unavailable = boundary.call_err(
        "get_file_extraction",
        json!({
            "collectionId": collection, "fileId": file_id, "revision": "not-retained", "ranges": [],
        }),
    );
    assert_eq!(unavailable["code"], "artifact_not_found");
    assert_eq!(unavailable["file_id"], file_id);
    assert_eq!(unavailable["revision"], "not-retained");

    let out_of_range = boundary.call_err(
        "get_file_extraction",
        json!({
            "collectionId": collection, "fileId": file_id, "revision": revision,
            "ranges": [{ "start_byte": 1, "end_byte": 2 }],
        }),
    );
    assert_eq!(out_of_range["code"], "invalid_range");

    let missing = boundary.call_err(
        "get_file_extraction",
        json!({
            "collectionId": collection, "fileId": "0".repeat(64), "revision": null, "ranges": [],
        }),
    );
    assert_eq!(missing["code"], "file_not_found");
}

#[test]
fn trash_hides_and_restore_exposes_the_same_evidence() {
    let boundary = Boundary::new();
    let collection = boundary.create_collection("Trash");
    let path = boundary.write_file("trash.txt", "Kept for later.\n".as_bytes());
    boundary.import(&collection, &[path]);
    let file = boundary.only_file(&collection);
    let file_id = file["id"].as_str().unwrap();
    let extraction = boundary.extraction(&collection, file_id);
    let revision = extraction["revision"].as_str().unwrap().to_string();

    boundary
        .call(
            "trash_file",
            json!({ "collectionId": collection, "fileId": file_id }),
        )
        .expect("trash_file should succeed");

    let active = boundary.files(&collection, false, "tra", 0, 10);
    assert_eq!(active["total"], 0);
    assert_eq!(active["files"], json!([]));
    let with_trashed = boundary.files(&collection, true, "tra", 0, 10);
    assert_eq!(with_trashed["total"], 1);
    assert_eq!(with_trashed["files"][0]["membership"]["state"], "trashed");
    assert!(with_trashed["files"][0]["membership"]["at"].is_string());
    let trashed_read = boundary.call_err(
        "get_file_extraction",
        json!({
            "collectionId": collection, "fileId": file_id, "revision": null, "ranges": [],
        }),
    );
    assert_eq!(trashed_read["code"], "file_not_found");
    let named = boundary
        .call(
            "get_file_extraction",
            json!({
                "collectionId": collection, "fileId": file_id, "revision": revision, "ranges": [],
            }),
        )
        .expect("a named extraction is readable in trash even without ranges");
    assert_eq!(named["markdown"], "Kept for later.\n");
    assert_eq!(named["current_revision"], revision.as_str());
    assert_eq!(
        named["file"]["membership"],
        with_trashed["files"][0]["membership"]
    );

    boundary
        .call(
            "restore_file",
            json!({ "collectionId": collection, "fileId": file_id }),
        )
        .expect("restore_file should succeed");

    let active = boundary.files(&collection, false, "tra", 0, 10);
    assert_eq!(active["total"], 1);
    assert_eq!(active["files"][0]["id"], file_id);
    assert_eq!(active["files"][0]["membership"]["state"], "active");
    let restored = boundary.extraction(&collection, file_id);
    assert_eq!(
        restored["revision"],
        revision.as_str(),
        "restoring does not re-extract anything"
    );
}

#[test]
fn file_batch_matching_ids_use_the_catalog_view_and_filename_query() {
    let boundary = Boundary::new();
    let collection = boundary.create_collection("Filename selection");
    let other = boundary.create_collection("Not selected");
    let report = boundary.write_file("Climate report.txt", b"First source.");
    let archive = boundary.write_file("Climate republic.txt", b"Second source.");
    let distractor = boundary.write_file("Notes.txt", b"Climate report keyword in the body only.");
    boundary.import(&collection, &[report.clone(), archive, distractor]);
    boundary.import(&other, &[report]);
    eventually(
        || boundary.files(&collection, false, "", 0, 10),
        |page| page["total"] == 3,
    );
    let page = boundary.files(&collection, false, " climate rep. ", 0, 10);
    assert_eq!(page["total"], 2);
    let first = &page["files"][0]["id"];
    let second = &page["files"][1]["id"];
    boundary
        .call(
            "trash_file",
            json!({"collectionId": collection, "fileId": second}),
        )
        .unwrap();

    let matches = |trashed: bool, query: &str| {
        eventually(
            || {
                boundary
                    .call(
                        "get_matching_file_ids",
                        json!({"collectionId": collection, "trashed": trashed, "query": query}),
                    )
                    .unwrap_or_else(|error| error)
            },
            Value::is_array,
        )
    };
    assert_eq!(matches(false, " climate rep. "), json!([first]));
    assert_eq!(matches(true, r#""climate" -rep"#), json!([second]));
    let visible = matches(false, " ");
    let visible = visible.as_array().unwrap();
    assert_eq!(visible.len(), 2);
    assert!(visible.contains(first));
    assert!(!visible.contains(second));
    assert_eq!(matches(true, " "), json!([second]));
    assert_eq!(matches(true, "--- ..."), json!([]));

    let unnamed = "a".repeat(64);
    boundary.add_unknown_member(&collection, &unnamed);
    eventually(
        || boundary.files(&collection, false, "", 0, 10),
        |page| page["total"] == 3,
    );
    let error = boundary.call_err(
        "get_matching_file_ids",
        json!({
            "collectionId": collection, "trashed": true, "query": "climate",
        }),
    );
    assert_eq!(error["message"], "The file list is incomplete");
}

#[test]
fn file_batch_trash_uses_current_membership_not_the_catalog() {
    let boundary = Boundary::new();
    let collection = boundary.create_collection("Trash selection");
    let note = boundary.write_file("Note.txt", b"Retained evidence.");
    boundary.import(&collection, &[note]);
    let member = boundary.only_file(&collection);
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
    boundary.add_unknown_member(&collection, &unreadable);

    let ids = json!([id, id, remote, no_original, unreadable, missing]);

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
    let report = boundary
        .call(
            "trash_files",
            json!({"collectionId": collection, "fileIds": ids}),
        )
        .unwrap();
    assert_eq!(report, json!({"completed": 2, "skipped": 3, "failed": 0}));
    let peer = boundary
        .call(
            "get_file",
            json!({"collectionId": collection, "fileId": remote}),
        )
        .unwrap();
    assert_eq!(
        peer["membership"]["at"], stamp,
        "do not rewrite the winning trash record"
    );
    eventually(
        || boundary.files(&collection, true, "", 0, 10),
        |page| page["total"] == 3,
    );
    let files = eventually(
        || boundary.files(&collection, false, "", 0, 10),
        |page| page["total"] == 1,
    );
    assert_eq!(files["files"][0]["id"], unreadable);
    assert_eq!(files["files"][0]["status"]["status"], "waiting_for_content");
    let retained = boundary
        .call(
            "get_file_extraction",
            json!({
                "collectionId": collection, "fileId": id, "revision": revision, "ranges": [],
            }),
        )
        .unwrap();
    assert_eq!(retained["markdown"], "Retained evidence.\n");
}

#[test]
fn file_batch_restore_skips_ineligible_members_and_refreshes_search() {
    let boundary = Boundary::new();
    let collection = boundary.create_collection("Restore selection");
    let first = boundary.write_file("Retained first.txt", b"Peregrine sighting.");
    let second = boundary.write_file("Retained second.txt", b"Peregrine nest.");
    let active = boundary.write_file("Other.txt", b"Unrelated evidence.");
    boundary.import(&collection, &[first, second, active]);
    let page = eventually(
        || boundary.files(&collection, false, "", 0, 10),
        |page| page["total"] == 3,
    );
    let rows = page["files"].as_array().unwrap();
    let file_id = |name| {
        rows.iter().find(|row| row["name"] == name).unwrap()["id"]
            .as_str()
            .unwrap()
    };
    let first = file_id("Retained first.txt");
    let second = file_id("Retained second.txt");
    let active = file_id("Other.txt");
    let revision = boundary.extraction(&collection, first)["revision"].clone();
    let batch = |command, ids| {
        boundary
            .call(command, json!({"collectionId": collection, "fileIds": ids}))
            .unwrap()
    };
    let state = boundary._app.state::<AppState>();
    let namespace = NamespaceId::from_str(&collection).unwrap();
    let search = || {
        tauri::async_runtime::block_on(async {
            state
                .research()
                .search(namespace, "peregrine", 0, 10)
                .await
                .unwrap()
        })
    };
    assert_eq!(
        batch("trash_files", json!([first, second])),
        json!({"completed": 2, "skipped": 0, "failed": 0})
    );
    assert_eq!(
        boundary.files(&collection, false, "retained", 0, 10)["total"],
        0
    );
    assert_eq!(search().total_hits, 0);

    let unreadable = "3".repeat(64);
    let missing = "4".repeat(64);
    boundary.add_unknown_member(&collection, &unreadable);
    let report = batch(
        "restore_files",
        json!([first, first, second, active, active, missing, unreadable]),
    );
    assert_eq!(report, json!({"completed": 2, "skipped": 3, "failed": 0}));
    assert_eq!(
        boundary.files(&collection, false, "retained", 0, 10)["total"],
        2
    );
    let hits = search().hits;
    assert_eq!(hits.len(), 2);
    assert!(hits
        .iter()
        .any(|hit| hit.file_id == first && revision == hit.revision));
    assert!(hits.iter().any(|hit| hit.file_id == second));
}

#[test]
fn file_batch_reextraction_uses_local_originals_and_reports_partial_success() {
    let boundary = Boundary::new();
    let collection = boundary.create_collection("Re-extract selection");
    let note = boundary.write_file("Selected.txt", b"Selected evidence.");
    boundary.import(&collection, &[note]);
    let member = boundary.only_file(&collection);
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
                    "collectionId": collection, "fileId": id,
                }),
            )
            .unwrap()
    };
    assert_eq!(history(&pending.file_id), json!([]));
    let ids = json!([
        selected_id,
        &pending.file_id,
        &broken.file_id,
        &remote.file_id,
        unavailable,
        &pending.file_id
    ]);
    boundary.write_membership(
        &collection,
        &remote.file_id,
        "Peer.txt",
        Membership::Trashed {
            by: boundary.author(),
            at: "2025-01-01T00:00:00Z".into(),
        },
    );
    let defaults = boundary.call("get_ocr_settings", json!({})).unwrap();
    let preferences = json!({
        "engine": "tesseract", "languages": ["deu"], "tessdata": "best", "paddle_model": null,
        "detect_page_orientation": true,
    });
    boundary
        .call(
            "reextract_files",
            json!({
                "collectionId": collection, "fileIds": ids, "preferences": preferences,
            }),
        )
        .unwrap();
    let progress = boundary.call("get_pipeline_progress", json!({})).unwrap();
    let snapshot = progress
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["collection_id"] == collection)
        .unwrap();
    let result = &snapshot["reextraction"];
    assert_eq!(result["total"], 5);
    assert_eq!(result["done"], 5);
    assert_eq!(result["active"], false);
    assert_eq!(result["skipped"], 2);
    assert_eq!(result["failed"], 1);
    assert!(!result["first_error"].as_str().unwrap().is_empty());

    let pending_history = history(&pending.file_id);
    assert_eq!(
        pending_history.as_array().unwrap().len(),
        1,
        "duplicates run once"
    );
    assert_eq!(pending_history[0]["current"], true);
    assert_eq!(pending_history[0]["ocr"], preferences);
    let selected_history = history(selected_id);
    assert_eq!(selected_history.as_array().unwrap().len(), 2);
    assert_eq!(selected_history[0]["ocr"], preferences);
    assert_eq!(selected_history[1]["revision"], original_selection);
    assert_eq!(selected_history[1]["current"], false);
    assert_eq!(
        boundary.extraction(&collection, selected_id)["revision"],
        selected_history[0]["revision"]
    );
    assert_eq!(
        boundary.call("get_ocr_settings", json!({})).unwrap(),
        defaults
    );
    assert_eq!(history(&broken.file_id), json!([]));
    assert_eq!(history(&remote.file_id), json!([]));
}

#[test]
fn listing_pages_are_bounded() {
    let boundary = Boundary::new();
    let collection = boundary.create_collection("Paging");
    let path = boundary.write_file("one.txt", "One.\n".as_bytes());
    boundary.import(&collection, &[path]);

    let empty = eventually(
        || boundary.files(&collection, false, "", 0, 0),
        |page| page["total"] == 1,
    );
    assert_eq!(empty["total"], 1);
    assert_eq!(empty["files"], json!([]));

    let beyond = boundary.files(&collection, false, "", usize::MAX, 10);
    assert_eq!(beyond["total"], 1);
    assert_eq!(beyond["offset"], 0);
    assert_eq!(beyond["files"][0]["name"], "one.txt");
}

#[test]
fn listing_window_tracks_an_anchor_across_catalog_versions() {
    let boundary = Boundary::new();
    let collection = boundary.create_collection("Anchored listing");
    let window = |anchor: Option<&str>, query: &str, trashed: bool, offset: usize| {
        boundary
            .call(
                "get_files",
                json!({
                    "collectionId": collection, "trashed": trashed,
                    "query": query, "offset": offset, "limit": 2, "anchorFileId": anchor,
                }),
            )
            .unwrap()
    };
    let version = |page: &Value| page["version"].as_str().unwrap().parse::<usize>().unwrap();

    let empty = window(None, "", false, usize::MAX);
    assert_eq!(empty["offset"], 0);
    assert_eq!(empty["total"], 0);
    assert_eq!(empty["files"], json!([]));

    let bravo = boundary.write_file("Bravo.txt", b"Second source.");
    let charlie = boundary.write_file("Charlie.txt", b"Third source.");
    boundary.import(&collection, &[charlie, bravo]);
    let initial = eventually(|| window(None, "", false, 0), |page| page["total"] == 2);
    assert!(version(&initial) > version(&empty));
    assert_eq!(initial["files"][0]["name"], "Bravo.txt");
    assert_eq!(initial["files"][1]["name"], "Charlie.txt");
    let anchor = initial["files"][0]["id"].as_str().unwrap();
    let anchored = window(Some(anchor), "", false, 1);
    assert_eq!(anchored["offset"], 0);
    assert_eq!(anchored["files"][0]["id"], anchor);

    let alpha = boundary.write_file("Alpha.txt", b"First source.");
    boundary.import(&collection, &[alpha]);
    let moved = eventually(
        || window(Some(anchor), "", false, 0),
        |page| page["total"] == 3,
    );
    assert!(version(&moved) > version(&anchored));
    assert_eq!(moved["offset"], 1);
    assert_eq!(moved["files"][0]["id"], anchor);
    assert_eq!(moved["files"][1]["name"], "Charlie.txt");

    let missing = window(Some("missing"), "", false, usize::MAX);
    assert_eq!(missing["offset"], 2);
    assert_eq!(missing["files"].as_array().unwrap().len(), 1);
    assert_eq!(missing["files"][0]["name"], "Charlie.txt");
    let filtered = window(Some(anchor), "Charlie", false, usize::MAX);
    assert_eq!(filtered["offset"], 0);
    assert_eq!(filtered["total"], 1);
    assert_eq!(filtered["files"][0]["name"], "Charlie.txt");

    boundary
        .call(
            "trash_file",
            json!({"collectionId": collection, "fileId": anchor}),
        )
        .unwrap();
    let active = window(Some(anchor), "", false, 0);
    assert_eq!(active["offset"], 0);
    assert_eq!(active["total"], 2);
    assert_eq!(active["files"][0]["name"], "Alpha.txt");
    let alpha = active["files"][0]["id"].as_str().unwrap();
    let charlie = active["files"][1]["id"].as_str().unwrap();
    boundary
        .call(
            "trash_file",
            json!({"collectionId": collection, "fileId": alpha}),
        )
        .unwrap();
    let trash = window(Some(anchor), "", true, 0);
    assert_eq!(trash["offset"], 1);
    assert_eq!(trash["total"], 2);
    assert_eq!(trash["files"].as_array().unwrap().len(), 1);
    assert_eq!(trash["files"][0]["id"], anchor);

    let outside_trash = window(Some(charlie), "", true, 0);
    assert_eq!(outside_trash["offset"], 0);
    assert_eq!(outside_trash["total"], 2);
    assert_eq!(outside_trash["files"][0]["id"], alpha);

    let filtered_trash = window(Some(anchor), "Alpha", true, usize::MAX);
    assert_eq!(filtered_trash["offset"], 0);
    assert_eq!(filtered_trash["total"], 1);
    assert_eq!(filtered_trash["files"][0]["id"], alpha);
}

#[test]
fn orphaned_catalog_rows_do_not_expose_a_removed_collection() {
    let boundary = Boundary::new();
    let collection = boundary.create_collection("Removed");
    let path = boundary.write_file("note.txt", b"Stored before removal.");
    boundary.import(&collection, &[path]);
    boundary.only_file(&collection);

    // Simulate namespace removal with unsuccessful index cleanup.
    let state = boundary._app.state::<AppState>();
    let namespace = NamespaceId::from_str(&collection).unwrap();
    tauri::async_runtime::block_on(async {
        state.pipeline.unwatch(&namespace).await.unwrap();
        state.storage.remove_collection(namespace).await.unwrap();
    });

    let error = boundary.call_err(
        "get_files",
        json!({
            "collectionId": collection, "trashed": true,
            "query": "", "offset": 0, "limit": 10,
        }),
    );
    assert_eq!(error["code"], "collection_not_found");
    for (command, args) in [
        (
            "get_matching_file_ids",
            json!({"collectionId": collection, "trashed": true, "query": ""}),
        ),
        (
            "trash_files",
            json!({"collectionId": collection, "fileIds": []}),
        ),
        (
            "reextract_files",
            json!({"collectionId": collection, "fileIds": [], "preferences": OcrPreferences::default()}),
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
    boundary.import(&collection, &[fixture_path("resource.pdf")]);
    let file = boundary.only_file(&collection);
    let file_id = file["id"].as_str().unwrap();
    let extraction = boundary.extraction(&collection, file_id);
    let figures = extraction["figures"].as_array().unwrap();
    assert_eq!(figures.len(), 1);
    assert_eq!(figures[0]["occurrence"], 0);
    assert_eq!(figures[0]["mime"], "image/jpeg");
    let revision = extraction["revision"].as_str().unwrap().to_string();

    let body = boundary
        .invoke(
            "get_file_figure",
            json!({
                "collectionId": collection,
                "fileId": file_id,
                "revision": revision,
                "occurrence": 0,
            }),
        )
        .expect("get_file_figure should succeed");
    let bytes = match body {
        InvokeResponseBody::Raw(bytes) => bytes,
        InvokeResponseBody::Json(_) => panic!("a figure is a binary response, not JSON"),
    };
    assert!(
        !bytes.is_empty(),
        "the figure is served as a binary response"
    );

    let unavailable_figure = boundary.call_err(
        "get_file_figure",
        json!({
            "collectionId": collection,
            "fileId": file_id,
            "revision": "not-the-current-revision",
            "occurrence": 0,
        }),
    );
    assert_eq!(unavailable_figure["code"], "artifact_not_found");

    let out_of_range = boundary.call_err(
        "get_file_figure",
        json!({
            "collectionId": collection,
            "fileId": file_id,
            "revision": revision,
            "occurrence": 1,
        }),
    );
    assert_eq!(out_of_range["code"], "invalid_range");
}
