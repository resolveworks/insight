//! Keep the signed update and its download URL on the Rust side. The UI can
//! only approve the version it was shown, never supply a package to install.

use std::sync::atomic::Ordering;
use std::sync::Mutex;
use std::time::Duration;

use serde::Serialize;
use tauri::{ipc::Channel, utils::platform::bundle_type, AppHandle, Runtime, State};
use tauri_plugin_dialog::{DialogExt, MessageDialogKind};
use tauri_plugin_updater::{Update, UpdaterExt};

use crate::core::AppState;
use crate::error::{CommandError, CommandResult, ResultExt};
use crate::{stop_background_work, SHUTTING_DOWN};

/// The release returned by the last successful check in this process.
#[derive(Default)]
pub struct PendingUpdate(Mutex<Option<Update>>);

/// Release information for review before downloading.
#[derive(Serialize)]
struct Release {
    version: String,
    notes: Option<String>,
}

/// Installed version, local preference and last check result. Reading is offline.
#[derive(Serialize)]
pub struct UpdateStatus {
    version: String,
    supported: bool,
    automatic: bool,
    available: Option<Release>,
}

fn supported() -> bool {
    use tauri::utils::config::BundleType::{App, AppImage, Deb, Msi, Nsis, Rpm};

    // Only offer formats we publish. In particular, a package manager's own
    // installation must not pick up the generic Linux AppImage entry.
    !tauri::is_dev()
        && !cfg!(debug_assertions)
        && matches!(bundle_type(), Some(App | AppImage | Deb | Rpm | Msi | Nsis))
}

/// Read the update settings and any release awaiting approval.
#[tauri::command]
pub async fn get_update_status<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, AppState>,
    pending: State<'_, PendingUpdate>,
) -> CommandResult<UpdateStatus> {
    let settings = state.settings.load().storage_err()?;
    let pending = pending.0.lock().unwrap();
    Ok(UpdateStatus {
        version: app.package_info().version.to_string(),
        supported: supported(),
        automatic: !settings.manual_update_checks_only,
        available: pending.as_ref().map(|update| Release {
            version: update.version.clone(),
            notes: update.body.clone(),
        }),
    })
}

/// Choose whether to contact GitHub at startup on this device.
#[tauri::command]
pub async fn set_automatic_update_checks(
    state: State<'_, AppState>,
    enabled: bool,
) -> CommandResult<()> {
    state
        .settings
        .update(|settings| settings.manual_update_checks_only = !enabled)
        .storage_err()
}

/// Check the configured release feed without downloading an installer.
#[tauri::command]
pub async fn check_for_update<R: Runtime>(
    app: AppHandle<R>,
    pending: State<'_, PendingUpdate>,
) -> CommandResult<()> {
    if !supported() {
        return Err(CommandError::external(
            "Updates require a packaged release build",
        ));
    }
    let updater = app
        .updater_builder()
        // Bound stalled connections, not the total duration of a large download.
        .configure_client(|client| client.read_timeout(Duration::from_secs(30)))
        .build()
        .external_err()?;
    let update = updater.check().await.external_err()?;
    *pending.0.lock().unwrap() = update;
    Ok(())
}

/// Download progress, followed by installation once verification succeeds.
#[derive(Serialize)]
#[serde(tag = "phase", rename_all = "snake_case")]
pub enum UpdateProgress {
    /// Downloading a package of known size.
    Downloading {
        /// Whole percentage of the package received.
        percent: u8,
    },
    /// The app is stopping and will restart after the installer runs.
    Installing,
}

/// Download the approved release. A failed transfer or signature check leaves
/// the running app and pending release untouched so the user can retry.
#[tauri::command]
pub async fn install_update<R: Runtime>(
    app: AppHandle<R>,
    pending: State<'_, PendingUpdate>,
    version: String,
    on_progress: Channel<UpdateProgress>,
) -> CommandResult<()> {
    let update = pending
        .0
        .lock()
        .unwrap()
        .as_ref()
        .filter(|update| update.version == version)
        .cloned()
        .ok_or_else(|| {
            CommandError::external("This update is no longer available. Check again.")
        })?;
    let mut downloaded = 0u64;
    let mut last = 0;
    let bytes = update
        .download(
            |size, total| {
                downloaded += size as u64;
                if let Some(total) = total.filter(|&n| n > 0) {
                    let percent = (downloaded * 100 / total) as u8;
                    if percent != last {
                        last = percent;
                        let _ = on_progress.send(UpdateProgress::Downloading { percent });
                    }
                }
            },
            || {},
        )
        .await
        .external_err()?;

    // Windows exits inside install(), and Tauri restarts cannot be deferred by
    // ExitRequested. In either case flush storage *before* handing off control.
    if SHUTTING_DOWN.swap(true, Ordering::SeqCst) {
        return Err(CommandError::external("Insight is already closing"));
    }
    let _ = on_progress.send(UpdateProgress::Installing);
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
                .message(format!(
                    "{error}\n\nInsight will restart. Try updating again from Settings."
                ))
                .title("Couldn’t install the update")
                .kind(MessageDialogKind::Error)
                .show(move |_| handle.request_restart());
        }
    }
    Ok(())
}
