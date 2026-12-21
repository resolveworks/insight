//! Model settings and interactive subscription sign-in. Credentials never
//! travel back to the webview.

use std::sync::Mutex;

use tauri::{ipc::Channel, State};
use tokio_util::sync::CancellationToken;

use crate::core::{
    providers::{
        self,
        subscriptions::{SignInPrompt, Subscription},
        ProviderChoice, ProviderSettings, ProviderStatus,
    },
    AppState,
};
use crate::error::{CommandError, CommandResult, ResultExt};

/// The one sign-in the Settings page can cancel.
#[derive(Default)]
pub struct PendingSignIn(Mutex<Option<CancellationToken>>);

fn subscription(vendor: &str) -> CommandResult<Subscription> {
    Subscription::for_vendor(vendor)
        .ok_or_else(|| CommandError::external("This provider does not support sign-in."))
}

/// All registered vendors and their local sign-in state.
#[tauri::command]
pub async fn list_providers(state: State<'_, AppState>) -> CommandResult<Vec<ProviderChoice>> {
    providers::choices(&state.config.data_dir)
        .await
        .external_err()
}

/// Read the current provider and validate it from the same settings snapshot.
#[tauri::command]
pub async fn get_provider_status(
    state: State<'_, AppState>,
) -> CommandResult<Option<ProviderStatus>> {
    let settings = state.settings.load().storage_err()?;
    Ok(match settings.provider {
        Some(provider) => Some(provider.status(&state.config.data_dir).await),
        None => None,
    })
}

/// Validate and save the complete model configuration without contacting the provider.
#[tauri::command]
pub async fn configure_provider(
    vendor: String,
    model: String,
    protocol: Option<String>,
    api_key: Option<String>,
    base_url: Option<String>,
    keep_api_key: bool,
    state: State<'_, AppState>,
) -> CommandResult<()> {
    let mut provider = ProviderSettings {
        family: match protocol {
            Some(protocol) => format!("{vendor}/{protocol}"),
            None => vendor,
        },
        model: model.trim().into(),
        api_key,
        base_url,
    };
    if keep_api_key {
        provider.retain_key(state.settings.load().storage_err()?.provider.as_ref())?;
    }
    provider.validate(&state.config.data_dir).await?;
    state
        .settings
        .update(|settings| settings.provider = Some(provider))
        .storage_err()
}

/// Disable Research without signing out of a subscription.
#[tauri::command]
pub async fn disable_provider(state: State<'_, AppState>) -> CommandResult<()> {
    state
        .settings
        .update(|settings| settings.provider = None)
        .storage_err()
}

/// Sign in without changing the saved model. Only prompts cross the channel.
#[tauri::command]
pub async fn sign_in_provider(
    vendor: String,
    on_prompt: Channel<SignInPrompt>,
    pending: State<'_, PendingSignIn>,
    state: State<'_, AppState>,
) -> CommandResult<()> {
    let plan = subscription(&vendor)?;
    let cancel = CancellationToken::new();
    {
        let mut active = pending.0.lock().expect("sign-in lock poisoned");
        if active.is_some() {
            return Err(CommandError::external("A sign-in is already in progress."));
        }
        *active = Some(cancel.clone());
    }
    let disconnected = cancel.clone();
    let result = tokio::select! {
        _ = cancel.cancelled() => Err(CommandError::external("Sign-in cancelled.")),
        result = plan.sign_in(&state.config.data_dir, move |prompt| {
            if on_prompt.send(prompt).is_err() { disconnected.cancel(); }
        }) => result.external_err(),
    };
    *pending.0.lock().expect("sign-in lock poisoned") = None;
    result
}

/// Stop waiting for the browser or device authorization.
#[tauri::command]
pub fn cancel_provider_sign_in(pending: State<'_, PendingSignIn>) {
    if let Some(cancel) = pending.0.lock().expect("sign-in lock poisoned").as_ref() {
        cancel.cancel();
    }
}

/// Forget this subscription's credentials. A saved model stays selected but
/// cannot be used until the user signs in again.
#[tauri::command]
pub async fn sign_out_provider(vendor: String, state: State<'_, AppState>) -> CommandResult<()> {
    subscription(&vendor)?
        .sign_out(&state.config.data_dir)
        .await
        .external_err()
}
