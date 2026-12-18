//! Keep the signed update and its download URL on the Rust side. The UI can
//! only approve the version it was shown, never supply a package to install.

use std::sync::atomic::Ordering;
use std::sync::Mutex;
use std::time::Duration;

use tauri::{utils::platform::bundle_type, AppHandle, Runtime, State};
use tauri_plugin_dialog::{DialogExt, MessageDialogKind};
use tauri_plugin_updater::{Update, UpdaterExt};

use crate::error::{CommandError, CommandResult, ResultExt};
use crate::{stop_background_work, SHUTTING_DOWN};

/// The release returned by the last successful check in this process.
#[derive(Default)]
pub struct PendingUpdate(Mutex<Option<Update>>);

fn supported() -> bool {
    use tauri::utils::config::BundleType::{App, AppImage, Deb, Msi, Nsis, Rpm};

    // Only offer formats we publish. In particular, a package manager's own
    // installation must not pick up the generic Linux AppImage entry.
    !tauri::is_dev()
        && !cfg!(debug_assertions)
        && matches!(bundle_type(), Some(App | AppImage | Deb | Rpm | Msi | Nsis))
}

/// Check the configured release feed without downloading an installer.
#[tauri::command]
pub async fn check_for_update<R: Runtime>(
    app: AppHandle<R>,
    pending: State<'_, PendingUpdate>,
) -> CommandResult<Option<String>> {
    if !supported() {
        return Ok(None);
    }
    let updater = app
        .updater_builder()
        // Bound stalled connections, not the total duration of a large download.
        .configure_client(|client| client.read_timeout(Duration::from_secs(30)))
        .build()
        .external_err()?;
    let update = updater.check().await.external_err()?;
    let version = update.as_ref().map(|u| u.version.clone());
    *pending.0.lock().unwrap() = update;
    Ok(version)
}

/// Download the approved release. A failed transfer or signature check leaves
/// the running app and pending release untouched so the user can retry.
#[tauri::command]
pub async fn install_update<R: Runtime>(
    app: AppHandle<R>,
    pending: State<'_, PendingUpdate>,
    version: String,
) -> CommandResult<()> {
    let update = pending
        .0
        .lock()
        .unwrap()
        .as_ref()
        .filter(|update| update.version == version)
        .cloned()
        .ok_or_else(|| CommandError::external("This update is no longer available."))?;
    let bytes = update.download(|_, _| {}, || {}).await.external_err()?;

    // Windows exits inside install(), and Tauri restarts cannot be deferred by
    // ExitRequested. In either case flush storage *before* handing off control.
    if SHUTTING_DOWN.swap(true, Ordering::SeqCst) {
        return Err(CommandError::external("Insight is already closing"));
    }
    let result = async {
        stop_background_work(&app).await?;
        tauri::async_runtime::spawn_blocking(move || update.install(bytes))
            .await
            .internal_err()?
            .external_err()
    }
    .await;
    // The core can no longer accept work. Even if installation failed, restart
    // rather than returning the user to a window backed by stopped services.
    match result {
        Ok(()) => app.request_restart(),
        Err(error) => {
            let handle = app.clone();
            app.dialog()
                .message(format!("{error}\n\nInsight will restart."))
                .title("Couldn’t install the update")
                .kind(MessageDialogKind::Error)
                .show(move |_| handle.request_restart());
        }
    }
    Ok(())
}
