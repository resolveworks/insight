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
use insight_lib::core::storage::{
    blob_key, doc_key, result_key, DocumentRecord, Evidence, FigureRef, Membership, ResultRecord,
};
use insight_lib::core::{AppEvent, AppState, Config, Storage};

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
        tauri::async_runtime::block_on(async move {
            doc.set_hash(author, doc_key(document_id).into_bytes(), missing, len)
                .await
                .expect("publishing the membership entry should succeed");
            doc.close()
                .await
                .expect("closing the replica should succeed");
        });
    }

    /// Publish a document's `blob/` entry pointing at other content, as a broken
    /// record from a peer would.
    fn repoint_original_entry(&self, collection: &str, document_id: &str) {
        let doc = self.collection_doc(collection);
        let author = self.author();
        tauri::async_runtime::block_on(async move {
            let other = doc
                .set_bytes(
                    author,
                    b"scratch/other-content".to_vec(),
                    b"this is not the original".to_vec(),
                )
                .await
                .expect("writing other content should succeed");
            doc.set_hash(author, blob_key(document_id).into_bytes(), other, 23)
                .await
                .expect("rewriting the original entry should succeed");
            doc.close()
                .await
                .expect("closing the replica should succeed");
        });
    }

    /// Store a `len`-byte sparse file as a member of `collection`, so its bytes
    /// are complete in the collection's blob store, and return its hash.
    ///
    /// The member is trashed immediately: the bytes are here for a figure to
    /// reference, and the pipeline has nothing to extract from them. The file is
    /// sparse and imported from its path, so it is never built in memory.
    fn store_sparse_blob(&self, collection: &str, name: &str, len: u64) -> String {
        let path = self._data.path().join(name);
        let file = std::fs::File::create(&path).expect("a sparse file");
        file.set_len(len).expect("a sparse file of len bytes");
        drop(file);

        let namespace = NamespaceId::from_str(collection).expect("a collection id");
        tauri::async_runtime::block_on(async move {
            let state = self._app.state::<AppState>();
            let storage = state.storage.read().await;
            let outcome = storage
                .import_original(namespace, &path)
                .await
                .expect("the sparse original is accepted");
            storage
                .trash_document(namespace, &outcome.document.id)
                .await
                .expect("the sparse member is trashed");
            outcome.document.id
        })
    }

    /// Publish an evidence record and the ready result that names it, as a
    /// peer's extraction would, and return the revision citations must name.
    ///
    /// The figure blobs the evidence references are whatever the caller
    /// arranged, which is how a peer's record looks while images download.
    fn publish_evidence(
        &self,
        collection: &str,
        document_id: &str,
        text: &str,
        figures: Vec<FigureRef>,
    ) -> String {
        let evidence = Evidence {
            text: text.to_string(),
            units: None,
            locations: Vec::new(),
            figures,
            diagnostics: Default::default(),
        };
        let doc = self.collection_doc(collection);
        let author = self.author();
        tauri::async_runtime::block_on(async move {
            let evidence_bytes = serde_json::to_vec(&evidence).expect("evidence serializes");
            let len = evidence_bytes.len() as u64;
            let evidence_hash = doc
                .set_bytes(author, b"scratch/evidence".to_vec(), evidence_bytes)
                .await
                .expect("the evidence is stored");
            doc.set_hash(
                author,
                blob_key(&evidence_hash.to_hex()).into_bytes(),
                evidence_hash,
                len,
            )
            .await
            .expect("the evidence blob entry is published");

            let result = ResultRecord::Ready {
                evidence: evidence_hash.to_hex(),
                mime: "text/plain".to_string(),
                units: None,
            };
            let result_bytes = serde_json::to_vec(&result).expect("the result serializes");
            let result_hash = doc
                .set_bytes(author, result_key(document_id).into_bytes(), result_bytes)
                .await
                .expect("the result is published");
            doc.close()
                .await
                .expect("closing the replica should succeed");
            result_hash.to_hex()
        })
    }

    /// Publish an active membership record for a document whose original bytes
    /// are not in this app's store, as a peer's entry looks before its content
    /// arrives.
    fn publish_member_without_original(&self, collection: &str, name: &str) -> String {
        let document_id = "b".repeat(64);
        let key = doc_key(&document_id).into_bytes();
        let record = self.member_record(name);
        let doc = self.collection_doc(collection);
        let author = self.author();
        tauri::async_runtime::block_on(async move {
            doc.set_bytes(author, key, record)
                .await
                .expect("the membership record is stored");
            doc.close()
                .await
                .expect("closing the replica should succeed");
        });
        document_id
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
    // These are formats Xberg knows about that this build has no extractor for:
    // they are what tells the reported surface apart from Xberg's own format
    // table, so a hardcoded list that drifts from the linked registrations is
    // caught here instead of silently promising an import that fails.
    for excluded in ["eml", "msg", "hwp", "svg"] {
        assert!(
            !extensions.contains(&excluded),
            "this build has no {excluded} extractor: {extensions:?}"
        );
    }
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
    let broken_id = report["accepted"][0]["document_id"]
        .as_str()
        .unwrap()
        .to_string();
    boundary.wait_for_status(&collection, &broken_id, "failed");

    // A document that extracts counts its units, from its published result.
    let blank = boundary.import(&collection, &[fixture_path("blank.pdf")]);
    let blank_id = blank["accepted"][0]["document_id"]
        .as_str()
        .unwrap()
        .to_string();
    let summary = boundary.wait_for_status(&collection, &blank_id, "ready");
    assert_eq!(summary["status"]["units"]["total"], 1);

    let counts = |boundary: &Boundary| {
        boundary
            .call("get_collections", json!({}))
            .expect("get_collections should succeed")[0]
            .clone()
    };
    let after_import = counts(&boundary);
    assert_eq!(after_import["document_count"], 2);
    assert_eq!(after_import["total_units"], 1);

    // Trash hides a document from the summary, restore brings it back; neither
    // re-extracts anything.
    boundary
        .call(
            "trash_document",
            json!({ "collectionId": collection, "documentId": blank_id }),
        )
        .expect("trash_document should succeed");
    let trashed = counts(&boundary);
    assert_eq!(trashed["document_count"], 1, "trash is not visible");
    assert_eq!(trashed["total_units"], Value::Null);

    boundary
        .call(
            "restore_document",
            json!({ "collectionId": collection, "documentId": blank_id }),
        )
        .expect("restore_document should succeed");
    assert_eq!(counts(&boundary), after_import);

    let progress = boundary
        .call("get_pipeline_progress", json!({}))
        .expect("get_pipeline_progress should succeed");
    assert!(progress.is_array());

    // Explicit pipeline actions on a document that is not in that state are
    // refused, not silently queued. The document's bytes are local, so the
    // refusal is about the action, not about missing content.
    let not_pending = boundary.call_err(
        "process_pending",
        json!({ "collectionId": collection, "documentId": broken_id }),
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
            json!({ "collectionId": collection, "documentId": broken_id }),
        )
        .expect("retry_extraction should accept a failed document");
}

#[test]
fn a_known_member_whose_content_has_not_arrived_is_counted_and_waits() {
    let boundary = Boundary::new();
    let collection = boundary.create_collection("Arriving");
    let path = boundary.write_file("note.txt", "Local bytes.\n".as_bytes());
    let report = boundary.import(&collection, &[path]);
    let local_id = report["accepted"][0]["document_id"]
        .as_str()
        .unwrap()
        .to_string();
    boundary.wait_for_status(&collection, &local_id, "ready");

    // A peer published the key; its record content has not downloaded.
    let arriving_id = "a".repeat(64);
    boundary.add_unknown_member(&collection, &arriving_id, "arriving.txt");

    let collections = boundary
        .call("get_collections", json!({}))
        .expect("get_collections should succeed");
    assert_eq!(
        collections[0]["document_count"], 2,
        "a known document is visible before its record arrives"
    );

    let page = boundary
        .call(
            "get_documents",
            json!({ "collectionId": collection, "includeTrashed": false, "offset": 0, "limit": 10 }),
        )
        .expect("get_documents should succeed");
    assert_eq!(page["total"], 2);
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

    // Opening the original, and any action that would read it, says the content
    // is still coming: that is a document state, not a failed operation.
    let original = boundary.call_err(
        "open_document_original",
        json!({ "collectionId": collection, "documentId": arriving_id }),
    );
    assert_eq!(original["code"], "waiting_for_content");
    assert_eq!(original["document_id"], arriving_id.as_str());

    let pending = boundary.call_err(
        "process_pending",
        json!({ "collectionId": collection, "documentId": arriving_id }),
    );
    assert_eq!(pending["code"], "waiting_for_content");

    // An unknown document is not a waiting one.
    let missing = boundary.call_err(
        "open_document_original",
        json!({ "collectionId": collection, "documentId": "0".repeat(64) }),
    );
    assert_eq!(missing["code"], "document_not_found");
}

#[test]
fn an_original_entry_naming_other_content_is_refused() {
    let boundary = Boundary::new();
    let collection = boundary.create_collection("Broken original");
    let text = "The stored original.\n";
    let path = boundary.write_file("original.txt", text.as_bytes());
    let report = boundary.import(&collection, &[path]);
    let document_id = report["accepted"][0]["document_id"]
        .as_str()
        .unwrap()
        .to_string();
    boundary.wait_for_status(&collection, &document_id, "ready");

    // A broken record names content that is not the document's own bytes.
    boundary.repoint_original_entry(&collection, &document_id);

    let refused = boundary.call_err(
        "open_document_original",
        json!({ "collectionId": collection, "documentId": document_id }),
    );
    assert_eq!(
        refused["code"], "storage_error",
        "a blob entry that names other content is a broken record, not the original"
    );
    assert!(
        refused["message"].as_str().unwrap().contains("points at"),
        "the refusal says what is wrong: {refused}"
    );

    // The document itself is unaffected: the broken entry is about its original
    // bytes only.
    let outline = boundary
        .call(
            "get_document_outline",
            json!({ "collectionId": collection, "documentId": document_id }),
        )
        .expect("get_document_outline should succeed");
    let revision = outline["revision"].as_str().unwrap().to_string();
    let read = boundary
        .call(
            "read_document",
            json!({ "collectionId": collection, "documentId": document_id, "revision": revision, "startByte": 0, "maxBytes": 4096 }),
        )
        .expect("read_document should succeed");
    let extracted: String = read["segments"]
        .as_array()
        .unwrap()
        .iter()
        .map(|segment| segment["text"].as_str().unwrap())
        .collect();
    assert_eq!(extracted.trim_end(), text.trim_end());

    // A trashed document's original is not openable at all.
    boundary
        .call(
            "trash_document",
            json!({ "collectionId": collection, "documentId": document_id }),
        )
        .expect("trash_document should succeed");
    let trashed = boundary.call_err(
        "open_document_original",
        json!({ "collectionId": collection, "documentId": document_id }),
    );
    assert_eq!(trashed["code"], "document_not_found");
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
        extracted, "Préface: the Café agrees. Another CAFÉ said so.\n",
        "reads return the canonical Markdown, not a second plain-text representation"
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

#[test]
fn a_figure_is_refused_by_size_before_its_bytes_are_read() {
    let boundary = Boundary::new();
    let collection = boundary.create_collection("Figure bounds");
    let path = boundary.write_file("note.txt", "Local bytes for a figure bound.\n".as_bytes());
    let report = boundary.import(&collection, &[path]);
    let document_id = report["accepted"][0]["document_id"]
        .as_str()
        .unwrap()
        .to_string();
    boundary.wait_for_status(&collection, &document_id, "ready");

    // An image larger than the read bound, complete in the collection: the
    // response is decided from the blob store's size, so no bytes of it are
    // read into a response.
    let oversize = boundary.store_sparse_blob(&collection, "oversize.bin", 64 * 1024 * 1024 + 1);
    boundary.publish_evidence(
        &collection,
        &document_id,
        "a document with one over-sized figure",
        vec![FigureRef {
            blob: oversize,
            mime: "image/png".to_string(),
            unit: None,
        }],
    );
    let outline = boundary
        .call(
            "get_document_outline",
            json!({ "collectionId": collection, "documentId": document_id }),
        )
        .expect("get_document_outline should succeed");
    assert_eq!(outline["figures"][0]["occurrence"], 0);
    let revision = outline["revision"].as_str().unwrap().to_string();

    let too_large = boundary.call_err(
        "get_document_figure",
        json!({
            "collectionId": collection,
            "documentId": document_id,
            "revision": revision,
            "occurrence": 0,
        }),
    );
    assert_eq!(too_large["code"], "figure_too_large");
    let message = too_large["message"].as_str().unwrap();
    assert!(
        message.contains("67108865") && message.contains("67108864"),
        "the error reports the stored size and the bound: {message}"
    );

    // An occurrence whose image has not downloaded is content that is still
    // arriving, not a bad request and not an extraction verdict.
    let arriving = "ab".repeat(32);
    boundary.publish_evidence(
        &collection,
        &document_id,
        "a document with one arriving figure",
        vec![FigureRef {
            blob: arriving,
            mime: "image/jpeg".to_string(),
            unit: None,
        }],
    );
    let outline = boundary
        .call(
            "get_document_outline",
            json!({ "collectionId": collection, "documentId": document_id }),
        )
        .expect("get_document_outline should succeed");
    let revision = outline["revision"].as_str().unwrap().to_string();
    let waiting = boundary.call_err(
        "get_document_figure",
        json!({
            "collectionId": collection,
            "documentId": document_id,
            "revision": revision,
            "occurrence": 0,
        }),
    );
    assert_eq!(waiting["code"], "waiting_for_content");

    // An occurrence the evidence does not have is out of range.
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

    // A trashed document exposes no figure at all.
    boundary
        .call(
            "trash_document",
            json!({ "collectionId": collection, "documentId": document_id }),
        )
        .expect("trash_document should succeed");
    let trashed = boundary.call_err(
        "get_document_figure",
        json!({
            "collectionId": collection,
            "documentId": document_id,
            "revision": revision,
            "occurrence": 0,
        }),
    );
    assert_eq!(trashed["code"], "document_not_found");
}

#[test]
fn a_member_waiting_for_its_original_is_not_a_failed_extraction() {
    let boundary = Boundary::new();
    let collection = boundary.create_collection("Arriving original");
    let document_id = boundary.publish_member_without_original(&collection, "arriving.txt");

    let summary = boundary
        .call(
            "get_document",
            json!({ "collectionId": collection, "documentId": document_id }),
        )
        .expect("get_document should succeed");
    assert_eq!(summary["name"], "arriving.txt");
    assert_eq!(summary["membership"]["state"], "active");
    assert_eq!(
        summary["status"],
        json!({ "status": "waiting_for_content" }),
        "a member whose original has not downloaded has nothing to extract yet"
    );

    let read = boundary.call_err(
        "read_document",
        json!({
            "collectionId": collection,
            "documentId": document_id,
            "revision": Value::Null,
            "startByte": 0,
            "maxBytes": 10,
        }),
    );
    assert_eq!(read["code"], "waiting_for_content");

    let figure = boundary.call_err(
        "get_document_figure",
        json!({
            "collectionId": collection,
            "documentId": document_id,
            "revision": "any-revision",
            "occurrence": 0,
        }),
    );
    assert_eq!(figure["code"], "waiting_for_content");
}
