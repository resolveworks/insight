pub mod commands;
pub mod core;
pub mod error;

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tauri::Manager;
use tauri_plugin_log::{log::LevelFilter, Target, TargetKind};
use tokio_util::sync::CancellationToken;

use crate::commands::collections::SharingStatusChanged;
use crate::commands::documents::CollectionInvalidated;
use crate::core::{AppEvent, AppState, Config};

/// How long exit waits for the app's background work before it stops waiting.
///
/// The wait is bounded so a worker that never returns delays the exit instead of
/// hanging it: an exit that is prevented and never completed would leave the
/// process running with no window and no way to stop it.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(10);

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
            if let Err(error) = task.await {
                tracing::warn!(error = %error, "Pipeline event forwarder did not stop cleanly");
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
/// whole wait is bounded by [`SHUTDOWN_TIMEOUT`].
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
    match tokio::time::timeout(SHUTDOWN_TIMEOUT, stopping).await {
        Ok(Ok(())) => tracing::info!("Stopped background work; exiting"),
        Ok(Err(error)) => {
            tracing::error!(error = %format!("{error:#}"), "Failed to stop background work; exiting")
        }
        Err(_) => tracing::warn!(
            timeout = ?SHUTDOWN_TIMEOUT,
            "Background work did not stop in time; exiting"
        ),
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(
            tauri_plugin_log::Builder::new()
                .targets([
                    Target::new(TargetKind::Stdout),
                    Target::new(TargetKind::LogDir { file_name: None }),
                ])
                .max_file_size(10 * 1024 * 1024)
                .level(LevelFilter::Info)
                .level_for("insight_lib", LevelFilter::Debug)
                .level_for("insight_core", LevelFilter::Debug)
                .level_for("milli", LevelFilter::Debug)
                .build(),
        )
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            // The log plugin installs its logger while plugins are set up, so
            // this is the earliest line that reaches a target.
            tracing::info!("Starting Insight");

            // Load config
            let config = Config::load_or_default();
            config.ensure_dirs()?;

            // Initialize state using Tauri's async runtime (fast, ~100ms)
            let (state, app_events_rx) = tauri::async_runtime::block_on(AppState::new(config))?;
            app.manage(state);
            let state = app.state::<AppState>();

            // Forward pipeline events to the frontend for the app's lifetime.
            app.manage(EventForwarder::spawn(app.handle().clone(), app_events_rx));

            // Restore the chat provider config from settings (no remote
            // connections opened yet) once the async runtime is up.
            let state_clone = state.inner().clone();

            tauri::async_runtime::spawn(async move {
                if let Err(e) = state_clone.restore_configs_from_settings().await {
                    tracing::error!(
                        error = %e,
                        "Failed to restore provider configuration from settings"
                    );
                }
            });

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::collections::get_collections,
            commands::collections::create_collection,
            commands::collections::delete_collection,
            commands::collections::share_collection,
            commands::collections::get_collection_sharing_status,
            commands::collections::import_collection,
            commands::documents::get_documents,
            commands::documents::get_document,
            commands::documents::get_document_outline,
            commands::documents::read_document,
            commands::documents::resolve_citation,
            commands::documents::find_in_document,
            commands::documents::search_documents,
            commands::documents::get_document_figure,
            commands::documents::open_document_original,
            commands::documents::start_import,
            commands::documents::get_import_capabilities,
            commands::documents::get_pipeline_progress,
            commands::documents::retry_extraction,
            commands::documents::process_pending,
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
        ])
        .build(tauri::generate_context!())
        .expect("error while building tauri application")
        .run(|app_handle, event| {
            // The run loop would exit as soon as the last window is gone. Take
            // that exit over once, stop the app's background work, and then let
            // the shutdown's own exit request end the process: this callback is
            // the only place that can wait for async work, and blocking it
            // would deadlock the event loop.
            if let tauri::RunEvent::ExitRequested { api, code, .. } = event {
                if SHUTDOWN_DONE.load(Ordering::SeqCst) {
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
                    if let Err(error) = stopped.await {
                        tracing::error!(
                            error = %error,
                            "Stopping background work panicked; exiting anyway"
                        );
                    }
                    SHUTDOWN_DONE.store(true, Ordering::SeqCst);
                    app_handle.exit(code);
                });
            }
        });
}
