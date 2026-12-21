//! Desktop sign-in for Rig's ChatGPT and GitHub Copilot subscriptions.

use std::path::Path;

use chatgpt::auth::Authenticator as ChatGptAuth;
use copilot::auth::Authenticator as CopilotAuth;
use rig_core::catalog::ModelSpec;
use rig_core::client::signed_in::SignedInModel;
use rig_core::providers::auth::{AuthError, DeviceCodeHandler, FileTokenStore, TokenStore};
use rig_core::providers::registry::ConnectError;
use rig_core::providers::{chatgpt, copilot};
use rig_core::serve::ErasedHandler;
use serde::Serialize;

/// A provider that Insight can sign in to with a subscription account.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Subscription {
    /// ChatGPT subscription.
    ChatGpt,
    /// GitHub Copilot subscription.
    Copilot,
}

/// User action needed to complete sign-in.
#[derive(Clone, Serialize)]
pub struct SignInPrompt {
    /// Authorization page, including for browser sign-in if it did not open.
    pub url: String,
    /// Code to enter on the authorization page, for device sign-in only.
    pub code: Option<String>,
}

impl Subscription {
    /// Recognize a subscription by its canonical Rig vendor ID.
    pub fn for_vendor(vendor: &str) -> Option<Self> {
        match vendor {
            chatgpt::PROVIDER_NAME => Some(Self::ChatGpt),
            copilot::PROVIDER_NAME => Some(Self::Copilot),
            _ => None,
        }
    }

    fn vendor(self) -> &'static str {
        match self {
            Self::ChatGpt => chatgpt::PROVIDER_NAME,
            Self::Copilot => copilot::PROVIDER_NAME,
        }
    }

    /// Check for stored sign-in credentials without contacting the provider.
    /// This does not verify that the credentials are still valid.
    pub async fn signed_in(self, data_dir: &Path) -> Result<bool, AuthError> {
        let record = token_store(data_dir)
            .load(self.vendor())
            .await
            .map_err(AuthError::Store)?;
        Ok(record.is_some())
    }

    /// Sign in explicitly, passing the user the browser URL or device code.
    /// ChatGPT uses Rig's browser flow with device fallback. Copilot uses the
    /// device flow when Rig needs a GitHub sign-in.
    pub async fn sign_in(
        self,
        data_dir: &Path,
        prompt: impl Fn(SignInPrompt) + Clone + Send + Sync + 'static,
    ) -> Result<(), AuthError> {
        let device_prompt = prompt.clone();
        let device = DeviceCodeHandler::new(move |code| {
            device_prompt(SignInPrompt {
                url: code.verification_uri,
                code: Some(code.user_code),
            });
        });
        let store = token_store(data_dir);
        let http = rig::rig_reqwest::shared();
        match self {
            Self::ChatGpt => {
                use chatgpt::auth::{AuthSource, SignInMethod};
                ChatGptAuth::new(AuthSource::OAuth, store, device, true)
                    .with_app_name("Insight")
                    .sign_in(&http, SignInMethod::Browser, move |event| {
                        if let chatgpt::auth::SignInPrompt::Browser(page) = event {
                            prompt(SignInPrompt {
                                url: page.authorize_url,
                                code: None,
                            });
                        }
                    })
                    .await?;
            }
            Self::Copilot => {
                CopilotAuth::new(copilot::auth::AuthSource::OAuth, store, device, true)
                    .auth_context(&http)
                    .await?;
            }
        }
        Ok(())
    }

    /// Forget the stored sign-in. Rig also attempts to revoke ChatGPT tokens;
    /// sign-out succeeds if they were forgotten locally even if revocation failed.
    pub async fn sign_out(self, data_dir: &Path) -> Result<(), AuthError> {
        let store = token_store(data_dir);
        match self {
            Self::ChatGpt => {
                chatgpt_auth(store)
                    .sign_out(&rig::rig_reqwest::shared())
                    .await?;
            }
            Self::Copilot => {
                let key = self.vendor();
                let _lock = store.lock(key).await.map_err(AuthError::Store)?;
                store.delete(key).await.map_err(AuthError::Store)?;
            }
        }
        Ok(())
    }
}

fn chatgpt_auth(store: FileTokenStore) -> ChatGptAuth {
    let device = DeviceCodeHandler::default();
    ChatGptAuth::new(chatgpt::auth::AuthSource::OAuth, store, device, false)
}

/// Use a subscription only for its own vendor, without prompting during Research.
pub(super) fn handler(
    data_dir: &Path,
    resolved: &super::ResolvedModel<'_>,
) -> Result<Option<ErasedHandler>, ConnectError> {
    let Some(plan) = Subscription::for_vendor(resolved.provider.vendor()) else {
        return Ok(None);
    };
    let mut spec = resolved
        .facts
        .spec()
        .cloned()
        .unwrap_or_else(|| ModelSpec::new(resolved.provider, resolved.model));
    spec.id = resolved.model.into(); // Keep a dated snapshot's exact ID.
    let http = rig::rig_reqwest::shared();
    let store = token_store(data_dir);
    Ok(Some(match plan {
        Subscription::ChatGpt => {
            ErasedHandler::new(SignedInModel::new(spec, chatgpt_auth(store), http)?)
        }
        Subscription::Copilot => {
            let device = DeviceCodeHandler::default();
            let auth = CopilotAuth::new(copilot::auth::AuthSource::OAuth, store, device, false);
            ErasedHandler::new(SignedInModel::new(spec, auth, http)?)
        }
    }))
}

fn token_store(data_dir: &Path) -> FileTokenStore {
    FileTokenStore::new(data_dir.join("credentials"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn copilot_sign_out_forgets_only_its_credentials_in_this_data_dir() {
        let app = tempfile::tempdir().unwrap();
        let other_app = tempfile::tempdir().unwrap();
        let store = FileTokenStore::new(app.path().join("credentials"));
        let other_store = FileTokenStore::new(other_app.path().join("credentials"));
        store.save(chatgpt::PROVIDER_NAME, "{}").await.unwrap();
        store.save(copilot::PROVIDER_NAME, "{}").await.unwrap();
        other_store
            .save(copilot::PROVIDER_NAME, "{}")
            .await
            .unwrap();

        assert!(Subscription::Copilot.signed_in(app.path()).await.unwrap());
        Subscription::Copilot.sign_out(app.path()).await.unwrap();
        assert!(!Subscription::Copilot.signed_in(app.path()).await.unwrap());
        assert!(Subscription::ChatGpt.signed_in(app.path()).await.unwrap());
        assert!(Subscription::Copilot
            .signed_in(other_app.path())
            .await
            .unwrap());
    }
}
