//! Desktop sign-in for Rig's ChatGPT and GitHub Copilot subscriptions.

use std::{path::Path, sync::Arc};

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

/// Why a signed-in model handler could not be built.
#[derive(Debug, thiserror::Error)]
pub enum SubscriptionModelError {
    /// The model belongs to another vendor, which must not receive this credential.
    #[error("{subscription} credentials cannot be used with model '{model}'")]
    WrongVendor {
        /// The subscription's display name.
        subscription: &'static str,
        /// The requested model's catalog reference.
        model: String,
    },
    /// Rig could not construct the model.
    #[error(transparent)]
    Connect(#[from] ConnectError),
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

    /// Display name of the subscription.
    pub fn name(self) -> &'static str {
        match self {
            Self::ChatGpt => chatgpt::PLAN_TITLE,
            Self::Copilot => "GitHub Copilot",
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
        prompt: impl Fn(SignInPrompt) + Send + Sync + 'static,
    ) -> Result<(), AuthError> {
        let prompt = Arc::new(prompt);
        let device_prompt = Arc::clone(&prompt);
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
                use chatgpt::auth::{AuthSource, Authenticator, SignInMethod};
                Authenticator::new(AuthSource::OAuth, store, device, true)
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
                use copilot::auth::{AuthSource, Authenticator};
                Authenticator::new(AuthSource::OAuth, store, device, true)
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
                use chatgpt::auth::{AuthSource, Authenticator};
                Authenticator::new(
                    AuthSource::OAuth,
                    store,
                    DeviceCodeHandler::default(),
                    false,
                )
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

    /// Build a handler with a fresh authenticator for this subscription's model.
    /// Requests can refresh stored credentials but never prompt for sign-in.
    pub fn handler(
        self,
        data_dir: &Path,
        spec: ModelSpec,
    ) -> Result<ErasedHandler, SubscriptionModelError> {
        if spec.provider.vendor() != self.vendor() {
            return Err(SubscriptionModelError::WrongVendor {
                subscription: self.name(),
                model: spec.reference(),
            });
        }

        let store = token_store(data_dir);
        let http = rig::rig_reqwest::shared();
        let device = DeviceCodeHandler::default();
        Ok(match self {
            Self::ChatGpt => {
                use chatgpt::auth::{AuthSource, Authenticator};
                let auth = Authenticator::new(AuthSource::OAuth, store, device, false);
                ErasedHandler::new(SignedInModel::new(spec, auth, http)?)
            }
            Self::Copilot => {
                use copilot::auth::{AuthSource, Authenticator};
                let auth = Authenticator::new(AuthSource::OAuth, store, device, false);
                ErasedHandler::new(SignedInModel::new(spec, auth, http)?)
            }
        })
    }
}

fn token_store(data_dir: &Path) -> FileTokenStore {
    FileTokenStore::new(data_dir.join("credentials"))
}

/// SignedInModel honors the ChatGPT dialect's endpoint environment overrides.
pub(super) fn chatgpt_endpoint() -> Result<String, rig_core::client::env::EnvError> {
    let dialect = &chatgpt::DIALECT;
    for name in [dialect.base_url_env, dialect.quirks.base_url_env_alias]
        .into_iter()
        .flatten()
    {
        if let Some(url) = rig_core::client::env::optional(name)? {
            return Ok(url);
        }
    }
    Ok(dialect.base_url.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rig_core::catalog::Catalog;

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

    #[test]
    fn subscription_rejects_another_vendors_model() {
        let app = tempfile::tempdir().unwrap();
        let spec = Catalog::builtin().resolve("openai/gpt-4o").unwrap().spec;
        for subscription in [Subscription::ChatGpt, Subscription::Copilot] {
            assert!(matches!(
                subscription.handler(app.path(), spec.clone()),
                Err(SubscriptionModelError::WrongVendor { .. })
            ));
        }
    }
}
