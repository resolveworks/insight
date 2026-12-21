//! Model settings: one choice per registered vendor, with Rig selecting the
//! protocol from the model unless explicitly overridden.

pub mod subscriptions;

use std::path::Path;

use rig_core::catalog::{Catalog, ModelFacts};
use rig_core::completion::ReplayTarget;
use rig_core::providers::gemini;
use rig_core::providers::openai::wire::OpenAiWire;
use rig_core::providers::registry::{ConnectError, Format, ProviderConfig, ProviderId};
use rig_core::serve::ErasedHandler;
use serde::{Deserialize, Serialize};
use subscriptions::Subscription;

/// The saved configuration. Only the redacted [`ProviderStatus`] reaches the UI.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderSettings {
    /// Registered vendor.
    pub vendor: String,
    /// Explicit protocol, otherwise Rig selects it from the model.
    pub protocol: Option<String>,
    /// Provider-side model identifier.
    pub model: String,
    /// API key, never a subscription credential.
    pub api_key: Option<String>,
    /// Custom endpoint, if any.
    pub base_url: Option<String>,
}

/// What Settings and Research can show about the saved configuration.
#[derive(Serialize)]
pub struct ProviderStatus {
    vendor: String,
    model: String,
    protocol: Option<String>,
    has_api_key: bool,
    base_url: Option<String>,
    /// Why the saved provider cannot be used, if unavailable.
    pub error: Option<String>,
}

/// One vendor and the configuration choices supplied by Rig.
#[derive(Serialize)]
pub struct ProviderChoice {
    vendor: &'static str,
    // None for providers that don't use account sign-in.
    signed_in: Option<bool>,
    protocols: Vec<Protocol>,
    models: Vec<ModelChoice>,
}

#[derive(Serialize)]
struct Protocol {
    id: &'static str,
    default_url: Option<String>,
    requires_key: bool,
}

#[derive(Serialize)]
struct ModelChoice {
    id: &'static str,
    name: &'static str,
    protocol: &'static str,
}

/// Errors configuring a model or accessing a local sign-in.
#[derive(Debug, thiserror::Error)]
pub enum ProviderRegistryError {
    /// Unknown provider or protocol.
    #[error("Unknown provider or protocol: {0}")]
    Unknown(String),
    /// No model was specified.
    #[error("Choose a model or enter a model name.")]
    MissingModel,
    /// A required key was not supplied.
    #[error("{0} requires an API key.")]
    MissingApiKey(&'static str),
    /// This provider has no default endpoint.
    #[error("{0} requires an API endpoint.")]
    MissingBaseUrl(&'static str),
    /// A saved credential may not follow a change of destination.
    #[error("Enter the API key for the new provider or endpoint.")]
    KeyMismatch,
    /// Subscription sign-in owns its credentials and endpoint.
    #[error("Use sign-in without an API key, protocol or endpoint override.")]
    SignInOnly,
    /// The subscription needs an interactive sign-in in Settings.
    #[error("Sign in to {0} in Settings to use this model.")]
    SignedOut(&'static str),
    /// Rig could not load a local sign-in.
    #[error(transparent)]
    Auth(#[from] rig_core::providers::auth::AuthError),
    /// Rig could not build the signed-in handler.
    #[error(transparent)]
    Subscription(#[from] ConnectError),
}

fn protocol(id: ProviderId) -> Protocol {
    let format = id.format().expect("registered protocol");
    let config = id.config("").expect("registered provider");
    Protocol {
        id: format.as_str(),
        default_url: (!config.base_url().is_empty()).then(|| config.base_url().into()),
        requires_key: id.requires_credential(),
    }
}

/// All registered vendors with their protocol defaults and tool-capable chat models.
/// Reading the choices never contacts a provider.
pub async fn choices(data_dir: &Path) -> Result<Vec<ProviderChoice>, ProviderRegistryError> {
    let mut choices = Vec::new();
    for id in ProviderId::all().filter(|id| ProviderId::catalog(id.vendor()) == Some(*id)) {
        let vendor = id.vendor();
        let (signed_in, protocols) = match Subscription::for_vendor(vendor) {
            Some(plan) => (Some(plan.signed_in(data_dir).await?), Vec::new()),
            None => {
                let mut ids: Vec<_> = ProviderId::vendor_selections(vendor).collect();
                ids.sort_by_key(|p| *p != id);
                (None, ids.into_iter().map(protocol).collect())
            }
        };
        let models = Catalog::builtin()
            .iter()
            .filter(|s| {
                s.provider.vendor() == vendor
                    && s.details.kind.is_none()
                    && !s.deprecated
                    && s.tools
            })
            .map(|s| ModelChoice {
                id: &s.id,
                name: &s.display_name,
                protocol: s.format().expect("registered model protocol").as_str(),
            })
            .collect();
        choices.push(ProviderChoice {
            vendor,
            signed_in,
            protocols,
            models,
        });
    }
    choices.sort_by_key(|choice| choice.vendor);
    Ok(choices)
}

struct ResolvedModel<'a> {
    provider: ProviderId,
    model: &'a str,
    facts: ModelFacts,
}

fn resolve<'a>(
    vendor: &str,
    model: &'a str,
    protocol: Option<&str>,
) -> Result<ResolvedModel<'a>, ProviderRegistryError> {
    let primary = ProviderId::catalog(vendor)
        .filter(ProviderId::is_registered)
        .ok_or_else(|| ProviderRegistryError::Unknown(vendor.into()))?;
    let facts = Catalog::builtin().facts(primary, model);
    let provider = match protocol {
        None => facts.spec().map_or(primary, |s| s.provider),
        Some(name) => Format::named(name)
            .and_then(|format| ProviderId::new(vendor, format))
            .ok_or_else(|| ProviderRegistryError::Unknown(format!("{vendor}/{name}")))?,
    };
    Ok(ResolvedModel {
        provider,
        model,
        facts,
    })
}

/// Rig's automatic protocol for a manually entered model, including dated snapshots.
pub fn model_protocol(vendor: &str, model: &str) -> Result<&'static str, ProviderRegistryError> {
    let id = resolve(vendor, model, None)?.provider;
    Ok(id.format().expect("registered protocol").as_str())
}

impl ProviderSettings {
    /// Keep a stored key only on the same vendor, protocol and endpoint.
    pub fn retain_key(&mut self, saved: Option<&Self>) -> Result<(), ProviderRegistryError> {
        let saved = saved.ok_or(ProviderRegistryError::KeyMismatch)?;
        if self.vendor != saved.vendor
            || self.protocol != saved.protocol
            || self.base_url != saved.base_url
            || (self.protocol.is_none()
                && model_protocol(&self.vendor, &self.model)?
                    != model_protocol(&saved.vendor, &saved.model)?)
        {
            return Err(ProviderRegistryError::KeyMismatch);
        }
        self.api_key.clone_from(&saved.api_key);
        Ok(())
    }

    /// Validate locally, without an authentication request or model probe.
    pub async fn validate(&self, data_dir: &Path) -> Result<(), ProviderRegistryError> {
        let (config, _) = self.configure()?;
        if let Some(plan) = Subscription::for_vendor(config.vendor()) {
            if !plan.signed_in(data_dir).await? {
                return Err(ProviderRegistryError::SignedOut(config.vendor()));
            }
        }
        Ok(())
    }

    /// Expose a single consistent snapshot without the saved secret.
    pub async fn status(self, data_dir: &Path) -> ProviderStatus {
        ProviderStatus {
            error: self.validate(data_dir).await.err().map(|e| e.to_string()),
            vendor: self.vendor,
            model: self.model,
            protocol: self.protocol,
            has_api_key: self.api_key.is_some(),
            base_url: self.base_url,
        }
    }

    fn configure(&self) -> Result<(ProviderConfig, ResolvedModel<'_>), ProviderRegistryError> {
        use ProviderRegistryError as Error;
        if self.model.trim().is_empty() {
            return Err(Error::MissingModel);
        }
        let resolved = resolve(&self.vendor, &self.model, self.protocol.as_deref())?;
        let id = resolved.provider;
        let subscription = Subscription::for_vendor(id.vendor()).is_some();
        let key = self.api_key.as_deref().unwrap_or_default();
        if subscription
            && (self.api_key.is_some() || self.base_url.is_some() || self.protocol.is_some())
        {
            return Err(Error::SignInOnly);
        }
        if !subscription && id.requires_credential() && key.trim().is_empty() {
            return Err(Error::MissingApiKey(id.vendor()));
        }
        let mut config = id.config(key).expect("registered provider");
        if let Some(url) = &self.base_url {
            config = config.with_base_url(url);
        }
        if config.base_url().trim().is_empty() {
            return Err(Error::MissingBaseUrl(id.vendor()));
        }
        Ok((config, resolved))
    }

    /// Build a per-run handler. Rig refreshes subscription credentials per request.
    pub(crate) fn build(&self, data_dir: &Path) -> Result<BuiltModel, ProviderRegistryError> {
        let (config, resolved) = self.configure()?;
        let model = resolved.model;
        let accepts = match &config {
            ProviderConfig::OpenAi(provider) => match OpenAiWire::new(provider.clone(), model) {
                OpenAiWire::Chat(wire) => wire.accepts(model),
                OpenAiWire::Responses(wire) => wire.accepts(model),
            },
            ProviderConfig::Anthropic(provider) => provider.completion(model).accepts(model),
            ProviderConfig::Gemini(provider) => {
                gemini::completion::GenerateContent::new(provider.clone(), model).accepts(model)
            }
        };
        let handler = subscriptions::handler(data_dir, &resolved)?.unwrap_or_else(|| {
            config.completion_handler(model, model, rig::rig_reqwest::shared(), resolved.facts)
        });
        Ok(BuiltModel {
            handler,
            native_images: accepts.user_images || accepts.tool_result_images,
        })
    }
}

pub(crate) struct BuiltModel {
    pub handler: ErasedHandler,
    pub native_images: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(vendor: &str, api_key: Option<&str>, base_url: Option<&str>) -> ProviderSettings {
        ProviderSettings {
            vendor: vendor.into(),
            protocol: None,
            model: "test-model".into(),
            api_key: api_key.map(Into::into),
            base_url: base_url.map(Into::into),
        }
    }

    #[tokio::test]
    async fn settings_offer_each_vendor_once_with_its_requirements() {
        let dir = tempfile::tempdir().unwrap();
        let list = choices(dir.path()).await.unwrap();
        assert!(list.windows(2).all(|p| p[0].vendor < p[1].vendor));
        let find = |vendor: &str| list.iter().find(|p| p.vendor == vendor).unwrap();
        for choice in &list {
            if choice.signed_in.is_none() {
                let primary = ProviderId::catalog(choice.vendor).unwrap();
                assert_eq!(choice.protocols[0].id, primary.format().unwrap().as_str());
                assert_eq!(
                    choice.protocols[0].requires_key,
                    primary.requires_credential()
                );
            }
            for model in &choice.models {
                let spec = Catalog::builtin()
                    .get_exact(ProviderId::catalog(choice.vendor).unwrap(), model.id)
                    .unwrap();
                assert!(spec.tools && !spec.deprecated && spec.details.kind.is_none());
            }
        }
        for vendor in ["chatgpt", "copilot"] {
            let choice = find(vendor);
            assert_eq!(choice.signed_in, Some(false));
            assert!(choice.protocols.is_empty());
            assert!(
                !choice.models.is_empty(),
                "{vendor} has no suggested models"
            );
        }
    }

    #[tokio::test]
    async fn a_subscription_needs_local_sign_in_and_rejects_key_and_endpoint_overrides() {
        let dir = tempfile::tempdir().unwrap();
        for vendor in ["chatgpt", "copilot"] {
            let mut provider = settings(vendor, None, None);
            assert!(matches!(
                provider.validate(dir.path()).await,
                Err(ProviderRegistryError::SignedOut(_))
            ));
            provider.api_key = Some("secret".into());
            assert!(matches!(
                provider.validate(dir.path()).await,
                Err(ProviderRegistryError::SignInOnly)
            ));
            provider.api_key = None;
            provider.base_url = Some("https://other.example".into());
            assert!(matches!(
                provider.validate(dir.path()).await,
                Err(ProviderRegistryError::SignInOnly)
            ));
        }
    }

    #[tokio::test]
    async fn validate_required_fields_and_allow_local_models_without_a_key() {
        let dir = tempfile::tempdir().unwrap();
        assert!(matches!(
            settings("openai", Some("  "), None)
                .validate(dir.path())
                .await,
            Err(ProviderRegistryError::MissingApiKey(_))
        ));
        assert!(matches!(
            settings("azure.openai", Some("key"), Some(" "))
                .validate(dir.path())
                .await,
            Err(ProviderRegistryError::MissingBaseUrl(_))
        ));
        assert!(matches!(
            settings("unknown", Some("key"), None)
                .validate(dir.path())
                .await,
            Err(ProviderRegistryError::Unknown(_))
        ));
        let provider = settings("ollama", None, None);
        provider.validate(dir.path()).await.unwrap();
    }

    #[test]
    fn native_images_follow_the_configured_model() {
        for (vendor, model, accepts_images) in [
            ("openai", "gpt-4o", true),
            ("anthropic", "claude-sonnet-4-6", true),
            ("gcp.gemini", "gemini-2.5-flash", true),
            ("deepseek", "deepseek-v4-pro", false),
        ] {
            let mut provider = settings(vendor, Some("test-key"), None);
            provider.model = model.into();
            assert_eq!(
                provider
                    .build(tempfile::tempdir().unwrap().path())
                    .unwrap()
                    .native_images,
                accepts_images,
                "{vendor}: {model}"
            );
        }
    }

    #[test]
    fn native_images_do_not_depend_on_the_endpoint_address() {
        for url in ["http://localhost:8080/v1", "https://example.com/v1"] {
            let provider = settings("llamacpp", None, Some(url));
            assert!(
                provider
                    .build(tempfile::tempdir().unwrap().path())
                    .unwrap()
                    .native_images
            );
        }
    }
}
