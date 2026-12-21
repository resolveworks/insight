//! Model settings: one choice per registered vendor, with Rig selecting the
//! protocol from the model unless explicitly overridden.

pub mod subscriptions;

use std::path::Path;

use rig_core::catalog::{Catalog, ModelSpec};
use rig_core::completion::ReplayTarget;
use rig_core::providers::gemini;
use rig_core::providers::openai::wire::OpenAiWire;
use rig_core::providers::registry::{Format, ProviderConfig, ProviderId};
use rig_core::serve::ErasedHandler;
use serde::{Deserialize, Serialize};
use subscriptions::Subscription;
use url::Url;

/// The saved configuration. Only the redacted [`ProviderStatus`] reaches the UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderSettings {
    /// A vendor for automatic selection, or `vendor/protocol` for an override.
    pub family: String,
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
    name: String,
    model: String,
    protocol: Option<String>,
    has_api_key: bool,
    base_url: Option<String>,
    /// Host and port, absent for session-dependent routing.
    pub destination: Option<String>,
    /// Why the saved provider cannot be used, if unavailable.
    pub error: Option<String>,
}

/// One vendor and the configuration choices supplied by Rig.
#[derive(Serialize)]
pub struct ProviderChoice {
    /// Stable provider identifier.
    pub vendor: &'static str,
    /// Display name.
    pub name: String,
    /// Whether this provider uses account sign-in instead of an API key.
    pub sign_in: bool,
    /// Whether Insight has stored a sign-in on this device.
    pub signed_in: bool,
    /// Available protocols, default first.
    pub protocols: Vec<Protocol>,
    /// Suggested research models, not an allowlist.
    pub models: Vec<ModelChoice>,
}

/// One registered protocol's configuration requirements.
#[derive(Serialize)]
pub struct Protocol {
    /// Identifier used for an explicit protocol override.
    pub id: &'static str,
    name: &'static str,
    /// The endpoint used without an override, if one exists.
    pub default_url: Option<String>,
    /// Whether an API key is required.
    pub requires_key: bool,
}

/// One suggested model.
#[derive(Serialize)]
pub struct ModelChoice {
    /// Provider-side model identifier.
    pub id: String,
    name: String,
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
    MissingApiKey(String),
    /// This provider has no default endpoint.
    #[error("{0} requires an API endpoint.")]
    MissingBaseUrl(String),
    /// This address is unsuitable for an API base URL.
    #[error("Enter an HTTP or HTTPS API endpoint without credentials, query or fragment.")]
    InvalidEndpoint,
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
    Subscription(#[from] subscriptions::SubscriptionModelError),
    /// Rig could not read its endpoint override.
    #[error(transparent)]
    Environment(#[from] rig_core::client::env::EnvError),
}

// Brand spelling only. Registration, capabilities and routing come from Rig.
fn display_name(vendor: &str) -> String {
    if let Some(plan) = Subscription::for_vendor(vendor) {
        return plan.name().into();
    }
    match vendor {
        "openai" => "OpenAI",
        "azure.openai" => "Azure OpenAI",
        "gcp.gemini" => "Google Gemini",
        "deepseek" => "DeepSeek",
        "huggingface" => "Hugging Face",
        "llamacpp" => "llama.cpp",
        "openrouter" => "OpenRouter",
        "minimax" => "MiniMax",
        "xai" => "xAI",
        "zai" => "Z.ai",
        _ => {
            let mut name = vendor.replace(['.', '-'], " ");
            if let Some(first) = name.get_mut(..1) {
                first.make_ascii_uppercase();
            }
            return name;
        }
    }
    .into()
}

fn protocol(id: ProviderId) -> Protocol {
    let format = id.format().expect("registered protocol");
    let config = id.config("").expect("registered provider");
    Protocol {
        id: format.as_str(),
        name: match format {
            Format::OpenAi => "OpenAI",
            Format::Anthropic => "Anthropic",
            Format::Gemini => "Gemini",
        },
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
        let plan = Subscription::for_vendor(vendor);
        let signed_in = match plan {
            Some(plan) => plan.signed_in(data_dir).await?,
            None => false,
        };
        let mut protocols: Vec<_> = ProviderId::vendor_selections(vendor).collect();
        protocols.sort_by_key(|p| *p != id);
        let mut models: Vec<_> = Catalog::builtin()
            .iter()
            .filter(|s| {
                s.provider.vendor() == vendor
                    && s.details.kind.is_none()
                    && !s.deprecated
                    && s.tools
            })
            .map(|s| ModelChoice {
                id: s.id.clone(),
                name: s.display_name.clone(),
                protocol: s.format().expect("registered model protocol").as_str(),
            })
            .collect();
        if plan == Some(Subscription::ChatGpt) {
            models.sort_by_key(|m| m.id != rig_core::providers::chatgpt::DEFAULT_MODEL);
        }
        choices.push(ProviderChoice {
            vendor,
            name: display_name(vendor),
            sign_in: plan.is_some(),
            signed_in,
            protocols: protocols.into_iter().map(protocol).collect(),
            models,
        });
    }
    choices.sort_by_cached_key(|choice| choice.name.to_lowercase());
    Ok(choices)
}

impl ProviderSettings {
    /// The vendor independent of any protocol override.
    fn vendor(&self) -> &str {
        self.family.split('/').next().unwrap_or_default()
    }

    fn selection(&self) -> Result<ProviderId, ProviderRegistryError> {
        let id = if self.family.contains('/') {
            ProviderId::resolve(&self.family).ok()
        } else {
            ProviderId::catalog(&self.family)
                .filter(ProviderId::is_registered)
                .map(|id| {
                    Catalog::builtin()
                        .get(id, &self.model)
                        .map_or(id, |r| r.spec.provider)
                })
        };
        id.ok_or_else(|| ProviderRegistryError::Unknown(self.family.clone()))
    }

    /// Keep a stored key only on the same vendor, protocol and endpoint.
    pub fn retain_key(&mut self, saved: Option<&Self>) -> Result<(), ProviderRegistryError> {
        let saved = saved.ok_or(ProviderRegistryError::KeyMismatch)?;
        if self.family != saved.family
            || self.base_url != saved.base_url
            || self.selection()? != saved.selection()?
        {
            return Err(ProviderRegistryError::KeyMismatch);
        }
        self.api_key.clone_from(&saved.api_key);
        Ok(())
    }

    /// Validate locally, without an authentication request or model probe.
    pub async fn validate(&self, data_dir: &Path) -> Result<Option<String>, ProviderRegistryError> {
        let built = self.build(data_dir)?;
        if let Some(plan) = Subscription::for_vendor(self.vendor()) {
            if !plan.signed_in(data_dir).await? {
                return Err(ProviderRegistryError::SignedOut(plan.name()));
            }
        }
        Ok(built.destination)
    }

    /// Expose a single consistent snapshot without the saved secret.
    pub async fn status(&self, data_dir: &Path) -> ProviderStatus {
        let result = self.validate(data_dir).await;
        ProviderStatus {
            vendor: self.vendor().into(),
            name: display_name(self.vendor()),
            model: self.model.clone(),
            protocol: self.family.split_once('/').map(|(_, p)| p.into()),
            has_api_key: self.api_key.is_some(),
            base_url: self.base_url.clone(),
            error: result.as_ref().err().map(ToString::to_string),
            destination: result.ok().flatten(),
        }
    }

    /// Build a per-run handler. Rig refreshes subscription credentials per request.
    pub(crate) fn build(&self, data_dir: &Path) -> Result<BuiltModel, ProviderRegistryError> {
        use ProviderRegistryError as Error;
        let model = self.model.trim();
        if model.is_empty() {
            return Err(Error::MissingModel);
        }
        let id = self.selection()?;
        let plan = Subscription::for_vendor(id.vendor());
        let key = self.api_key.as_deref().unwrap_or_default().trim();
        let custom = self
            .base_url
            .as_deref()
            .map(str::trim)
            .filter(|url| !url.is_empty());
        if plan.is_some() && (!key.is_empty() || custom.is_some() || self.family.contains('/')) {
            return Err(Error::SignInOnly);
        }
        if plan.is_none() && id.requires_credential() && key.is_empty() {
            return Err(Error::MissingApiKey(display_name(id.vendor())));
        }
        let mut config = id.config(key).expect("registered provider");
        if let Some(url) = custom {
            config = config.with_base_url(url);
        }
        let destination = match plan {
            Some(Subscription::Copilot) => None, // Session token determines the host.
            Some(Subscription::ChatGpt) => Some(host(&subscriptions::chatgpt_endpoint()?)?),
            None if config.base_url().is_empty() => {
                return Err(Error::MissingBaseUrl(display_name(id.vendor())))
            }
            None => Some(host(config.base_url())?),
        };
        let catalog = Catalog::builtin();
        let facts = catalog.facts(id, model);
        let accepts = match &config {
            ProviderConfig::OpenAi(provider) => {
                match OpenAiWire::new(provider.clone(), model).with_facts(facts.clone()) {
                    OpenAiWire::Chat(wire) => wire.accepts(model),
                    OpenAiWire::Responses(wire) => wire.accepts(model),
                }
            }
            ProviderConfig::Anthropic(provider) => provider
                .completion(model)
                .with_facts(facts.clone())
                .accepts(model),
            ProviderConfig::Gemini(provider) => {
                gemini::completion::GenerateContent::new(provider.clone(), model)
                    .with_facts(facts.clone())
                    .accepts(model)
            }
        };
        let handler = if let Some(plan) = plan {
            let mut spec = catalog
                .get(id, model)
                .map_or_else(|| ModelSpec::new(id, model), |r| r.spec.clone());
            spec.id = model.into(); // Preserve a dated snapshot matched to its base model.
            plan.handler(data_dir, spec)?
        } else {
            config.completion_handler(model, model, rig::rig_reqwest::shared(), facts)
        };
        Ok(BuiltModel {
            handler,
            native_images: accepts.user_images || accepts.tool_result_images,
            destination,
        })
    }
}

fn host(base_url: &str) -> Result<String, ProviderRegistryError> {
    let url = Url::parse(base_url).map_err(|_| ProviderRegistryError::InvalidEndpoint)?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.has_host()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(ProviderRegistryError::InvalidEndpoint);
    }
    Ok(url[url::Position::BeforeHost..url::Position::AfterPort].into())
}

pub(crate) struct BuiltModel {
    pub handler: ErasedHandler,
    pub native_images: bool,
    pub destination: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(family: &str, api_key: Option<&str>, base_url: Option<&str>) -> ProviderSettings {
        ProviderSettings {
            family: family.into(),
            model: "test-model".into(),
            api_key: api_key.map(Into::into),
            base_url: base_url.map(Into::into),
        }
    }

    #[tokio::test]
    async fn settings_offer_each_vendor_once_with_its_requirements() {
        let dir = tempfile::tempdir().unwrap();
        let list = choices(dir.path()).await.unwrap();
        assert!(list
            .windows(2)
            .all(|p| p[0].name.to_lowercase() < p[1].name.to_lowercase()));
        let find = |vendor: &str| list.iter().find(|p| p.vendor == vendor).unwrap();
        let local = find("ollama");
        assert_eq!(local.protocols[0].id, "openai");
        assert_eq!(local.protocols.len(), 2);
        assert!(!local.protocols[0].requires_key);
        assert!(local.protocols[0].default_url.is_some());
        assert!(find("azure.openai").protocols[0].default_url.is_none());
        let openai = find("openai");
        assert!(openai.protocols[0].requires_key);
        assert!(openai.models.iter().any(|m| m.id == "gpt-4o"));
        assert!(!openai
            .models
            .iter()
            .any(|m| m.id.starts_with("text-embedding-") || m.id == "gpt-4"));
        for vendor in ["chatgpt", "copilot"] {
            let choice = find(vendor);
            assert!(choice.sign_in && !choice.signed_in);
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
    async fn endpoints_must_be_http_addresses_without_embedded_secrets() {
        let dir = tempfile::tempdir().unwrap();
        for url in [
            "malformed",
            "file:///tmp/test",
            "https://user:pass@example.com",
            "https://example.com?token=key",
        ] {
            assert!(matches!(
                settings("ollama", None, Some(url))
                    .validate(dir.path())
                    .await,
                Err(ProviderRegistryError::InvalidEndpoint)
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
        assert_eq!(
            provider.validate(dir.path()).await.unwrap().as_deref(),
            Some("localhost:11434")
        );
    }

    #[test]
    fn native_images_follow_the_configured_model() {
        for (family, model, accepts_images) in [
            ("openai/openai", "gpt-4o", true),
            ("anthropic/anthropic", "claude-sonnet-4-6", true),
            ("gcp.gemini/gemini", "gemini-3-flash-preview", true),
            ("gcp.gemini/gemini", "gemini-2.5-flash", true),
            ("ollama/openai", "gemma3", true),
            ("deepseek/openai", "deepseek-flash", true),
            ("deepseek/openai", "deepseek-v4-pro", false),
        ] {
            let mut provider = settings(family, Some("test-key"), None);
            provider.model = model.into();
            assert_eq!(
                provider
                    .build(tempfile::tempdir().unwrap().path())
                    .unwrap()
                    .native_images,
                accepts_images,
                "{family}: {model}"
            );
        }
    }

    #[test]
    fn native_images_do_not_depend_on_the_endpoint_address() {
        for url in ["http://localhost:8080/v1", "https://example.com/v1"] {
            let provider = settings("llamacpp/openai", None, Some(url));
            assert!(
                provider
                    .build(tempfile::tempdir().unwrap().path())
                    .unwrap()
                    .native_images
            );
        }
    }
}
