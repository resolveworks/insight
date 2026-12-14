pub mod commands;
pub mod core;
pub mod error;

use std::sync::atomic::{AtomicBool, Ordering};

use log::LevelFilter;
use tauri::{Manager, WebviewWindowBuilder};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};
use tokio_util::sync::CancellationToken;

use crate::commands::collections::SharingStatusChanged;
use crate::commands::documents::CollectionInvalidated;
use crate::core::{AppEvent, AppState, Config, SearchIndexOpenError};

/// Whether the app's background work has been stopped, so the exit the shutdown
/// requests is not deferred a second time.
static SHUTDOWN_DONE: AtomicBool = AtomicBool::new(false);

/// Whether the shutdown is already running; an exit requested while it runs is
/// deferred to the one in flight instead of starting another.
static SHUTTING_DOWN: AtomicBool = AtomicBool::new(false);

/// The long-lived background task this boundary owns, and its stop signal.
///
/// The pipeline event forwarder is display state only, but it must not emit to
/// an app that is being torn down and it must not outlive the process: the exit
/// path cancels the token and awaits the task.
struct EventForwarder {
    cancel: CancellationToken,
    task: tokio::sync::Mutex<Option<tauri::async_runtime::JoinHandle<()>>>,
}

impl EventForwarder {
    /// Forward the pipeline's application events to the frontend until stopped.
    fn spawn<R: tauri::Runtime>(
        app: tauri::AppHandle<R>,
        mut events: tokio::sync::mpsc::UnboundedReceiver<AppEvent>,
    ) -> Self {
        let cancel = CancellationToken::new();
        let stopped = cancel.clone();
        let task = tauri::async_runtime::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    _ = stopped.cancelled() => break,
                    event = events.recv() => {
                        // No sender left means the pipeline is gone.
                        let Some(event) = event else { break };
                        forward(&app, event);
                    }
                }
            }
        });
        Self {
            cancel,
            task: tokio::sync::Mutex::new(Some(task)),
        }
    }

    /// Stop forwarding and wait for the task to finish.
    async fn stop(&self) {
        self.cancel.cancel();
        if let Some(task) = self.task.lock().await.take() {
            if task.await.is_err() {
                log::warn!("Pipeline event forwarder did not stop cleanly");
            }
        }
    }
}

/// Emit one application event to the frontend.
///
/// These are the only backend-to-frontend signals: a peer changed a collection,
/// sharing state changed, and pipeline progress moved. Listeners re-read
/// storage; nothing here carries collection contents.
fn forward<R: tauri::Runtime>(app: &tauri::AppHandle<R>, event: AppEvent) {
    use tauri::Emitter;

    match event {
        AppEvent::Progress(progress) => {
            let _ = app.emit("pipeline-progress", &progress);
        }
        AppEvent::CollectionInvalidated { namespace } => {
            let _ = app.emit(
                "collection-invalidated",
                CollectionInvalidated {
                    collection_id: namespace.to_string(),
                },
            );
        }
        AppEvent::SharingStatusChanged { namespace } => {
            let _ = app.emit(
                "sharing-status-changed",
                SharingStatusChanged {
                    namespace: namespace.map(|namespace| namespace.to_string()),
                },
            );
        }
    }
}

/// Stop the app's background work before the process exits.
///
/// The core's shutdown cancels its workers and watchers, awaits them and
/// flushes storage; the forwarder this boundary owns is stopped here too. The
/// wait completes before requesting exit; it never cuts a store flush short.
async fn stop_background_work<R: tauri::Runtime>(app_handle: &tauri::AppHandle<R>) {
    let state = app_handle.state::<AppState>();
    let forwarder = app_handle.state::<EventForwarder>();

    let stopping = async {
        // The forwarder is stopped even when the core's shutdown reports a
        // failure: it is this boundary's task, and nothing should emit once
        // teardown has started.
        let shutdown = state.shutdown().await;
        forwarder.stop().await;
        shutdown
    };
    match stopping.await {
        Ok(()) => log::info!("Stopped background work; exiting"),
        Err(_) => log::error!("Failed to stop background work; exiting"),
    }
}

// Dependency events can contain input paths, document text and provider
// responses. Only forward Insight's operational events to stdout and disk.
fn desktop_log() -> tauri_plugin_log::Builder {
    tauri_plugin_log::Builder::new()
        .max_file_size(10 * 1024 * 1024)
        .level(LevelFilter::Off)
        .level_for("insight_lib", LevelFilter::Info)
        .level_for("insight_core", LevelFilter::Info)
}

fn show_index_error(app: &tauri::AppHandle, error: &anyhow::Error) {
    log::error!("Could not open the local search index at startup");
    let handle = app.clone();
    app.dialog()
        .message(format!(
            "Insight couldn’t open the local search index.\n\n\
             Your documents and extractions are stored separately and haven’t been deleted.\n\n\
             Details: {}\n\n\
             Check available disk space and file permissions, then try again to restart Insight.",
            error.root_cause()
        ))
        .title("Insight couldn’t start")
        .kind(MessageDialogKind::Error)
        .buttons(MessageDialogButtons::OkCancelCustom(
            "Try again".into(),
            "Quit".into(),
        ))
        .show(move |retry| {
            if retry {
                handle.request_restart();
            } else {
                handle.exit(1);
            }
        });
}

/// Start the desktop app with its generated Tauri context.
pub fn run(context: tauri::Context<tauri::Wry>) {
    tauri::Builder::default()
        .plugin(desktop_log().build())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            // The log plugin installs its logger while plugins are set up, so
            // this is the earliest line that reaches a target.
            log::info!("Starting Insight");

            // Load config
            let config = Config::load_or_default();
            config.ensure_dirs()?;

            let (state, app_events_rx) = match tauri::async_runtime::block_on(AppState::new(config))
            {
                Ok(started) => started,
                Err(error) if error.is::<SearchIndexOpenError>() => {
                    show_index_error(app.handle(), &error);
                    return Ok(());
                }
                Err(error) => return Err(error.into()),
            };
            app.manage(state);
            let state = app.state::<AppState>();

            // Forward pipeline events to the frontend for the app's lifetime.
            app.manage(EventForwarder::spawn(app.handle().clone(), app_events_rx));

            // Only start the frontend once its commands have a working AppState.
            WebviewWindowBuilder::from_config(app.handle(), &app.config().app.windows[0])?
                .build()?;

            // Restore the chat provider config from settings (no remote
            // connections opened yet) once the async runtime is up.
            let state_clone = state.inner().clone();

            tauri::async_runtime::spawn(async move {
                if state_clone.restore_configs_from_settings().await.is_err() {
                    log::error!("Failed to restore provider configuration from settings");
                }
            });

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::collections::get_collections,
            commands::collections::create_collection,
            commands::collections::share_collection,
            commands::collections::get_collection_sharing_status,
            commands::collections::join_collection,
            commands::collections::remove_collection,
            commands::documents::get_documents,
            commands::documents::get_matching_document_ids,
            commands::documents::trash_documents,
            commands::documents::reextract_documents,
            commands::documents::get_document,
            commands::documents::get_document_extraction,
            commands::documents::get_extraction_history,
            commands::documents::get_document_figure,
            commands::documents::open_document_original,
            commands::documents::start_import,
            commands::documents::get_import_failures,
            commands::documents::get_import_capabilities,
            commands::documents::get_pipeline_progress,
            commands::documents::create_extraction,
            commands::documents::select_extraction,
            commands::documents::trash_document,
            commands::documents::restore_document,
            // Conversation commands
            commands::conversations::list_conversations,
            commands::conversations::load_conversation,
            commands::conversations::start_chat,
            commands::conversations::send_message,
            commands::conversations::cancel_generation,
            commands::conversations::delete_conversation,
            // Chat provider status
            commands::models::get_provider_status,
            // Provider management
            commands::providers::list_providers,
            commands::providers::list_provider_models,
            commands::providers::configure_provider,
            commands::providers::disable_provider,
            commands::providers::get_current_provider,
            commands::ocr::get_ocr_settings,
            commands::ocr::set_ocr_preferences,
        ])
        .build(context)
        .expect("error while building tauri application")
        .run(|app_handle, event| {
            // The run loop would exit as soon as the last window is gone. Take
            // that exit over once, stop the app's background work, and then let
            // the shutdown's own exit request end the process: this callback is
            // the only place that can wait for async work, and blocking it
            // would deadlock the event loop.
            if let tauri::RunEvent::ExitRequested { api, code, .. } = event {
                // A failed startup has no services to stop before quitting or restarting.
                if app_handle.try_state::<AppState>().is_none()
                    || SHUTDOWN_DONE.load(Ordering::SeqCst)
                {
                    return;
                }
                api.prevent_exit();
                if SHUTTING_DOWN.swap(true, Ordering::SeqCst) {
                    return;
                }

                let app_handle = app_handle.clone();
                let code = code.unwrap_or(0);
                tauri::async_runtime::spawn(async move {
                    // A panic while stopping must not leave the exit prevented
                    // forever: awaiting the task turns it into a log line and
                    // the process still exits.
                    let stopping = app_handle.clone();
                    let stopped = tauri::async_runtime::spawn(async move {
                        stop_background_work(&stopping).await;
                    });
                    if stopped.await.is_err() {
                        log::error!("Stopping background work panicked; exiting anyway");
                    }
                    SHUTDOWN_DONE.store(true, Ordering::SeqCst);
                    app_handle.exit(code);
                });
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use tauri::test::{mock_builder, mock_context, noop_assets};
    use tauri_plugin_log::{Target, TargetKind};

    #[tokio::test]
    async fn desktop_log_keeps_operational_outcomes_without_research_content() {
        let data = tempfile::tempdir().unwrap();
        let root = data.path();
        let config = Config {
            data_dir: root.to_owned(),
            iroh_dir: root.join("iroh"),
            search_dir: root.join("search"),
            conversations_dir: root.join("conversations"),
            settings_file: root.join("settings.json"),
        };
        config.ensure_dirs().unwrap();
        let log = desktop_log().targets([Target::new(TargetKind::Folder {
            path: root.to_owned(),
            file_name: Some("Insight".into()),
        })]);
        let app = mock_builder()
            .plugin(log.build())
            .build(mock_context(noop_assets()))
            .unwrap();
        let (state, _events) = AppState::new(config).await.unwrap();
        app.manage(state);
        let state = app.state::<AppState>();
        let collection =
            commands::collections::create_collection("private-collection".into(), state.clone())
                .await
                .unwrap();
        let id = serde_json::from_value(serde_json::json!(collection.id)).unwrap();
        let file = root.join("private-source.txt");
        std::fs::write(&file, "private-text").unwrap();
        let paths = [file, root.join("private-missing.txt")].map(|p| p.display().to_string());
        let report = commands::documents::start_import(paths.to_vec(), id, state.clone())
            .await
            .unwrap();
        assert_eq!(report.failed.len(), 1);
        assert_eq!(report.failed[0].path, paths[1]);

        // The missing conversation's identifier is in the error returned on the channel.
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let channel = tauri::ipc::Channel::new(move |body| {
            tx.send(body.deserialize::<serde_json::Value>()?).unwrap();
            Ok(())
        });
        commands::conversations::send_message(
            id,
            "private-conversation".into(),
            "private-question".into(),
            channel,
            state.clone(),
        )
        .await
        .unwrap();
        let event = rx.recv().await.unwrap();
        assert!(event["message"]
            .as_str()
            .unwrap()
            .contains("private-conversation"));
        state.shutdown().await.unwrap();
        log::error!(target: "rig_core", "private-provider-response");
        log::logger().flush();
        let output = std::fs::read_to_string(root.join("Insight.log")).unwrap();
        assert!(output.contains("Created collection"));
        assert!(output.contains("imported=1") && output.contains("failed=1"));
        assert!(output.contains("Research run failed"));
        assert!(!output.contains("private-"));
        assert!(!output.contains(&collection.id));
        assert!(!output.contains(&root.display().to_string()));
    }
}
