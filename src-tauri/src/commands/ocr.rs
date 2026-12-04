//! Device-local OCR preferences. Xberg manages downloads on use.

use tauri::State;

use crate::core::{
    ocr::{OcrPreferences, OcrSettings},
    AppState,
};
use crate::error::{CommandResult, ResultExt};

/// Read saved OCR preferences and available language choices without downloading data.
#[tauri::command]
pub async fn get_ocr_settings(state: State<'_, AppState>) -> CommandResult<OcrSettings> {
    let settings = state.settings.load().storage_err()?;
    OcrSettings::new(settings.ocr).external_err()
}

/// Save the user's preferences for subsequent imports and re-extraction runs.
#[tauri::command]
pub async fn set_ocr_preferences(
    preferences: OcrPreferences,
    state: State<'_, AppState>,
) -> CommandResult<()> {
    preferences.validate().external_err()?;
    state
        .settings
        .update(|settings| settings.ocr = preferences)
        .storage_err()
}
