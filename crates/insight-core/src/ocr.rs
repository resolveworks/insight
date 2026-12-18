//! Device-local OCR preferences projected onto Xberg's built-in engines.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use xberg::ocr::TessdataManager;
use xberg::plugins::OcrBackend;
use xberg::{
    OcrConfig, OcrPipelineConfig, OcrPipelineStage, PaddleOcrBackend, PaddleOcrConfig,
    TessdataModel,
};

/// Which local engine (or upstream fallback policy) to use when OCR is needed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OcrEngine {
    /// Keep Xberg's default engine and fallback behavior.
    #[default]
    Automatic,
    /// Tesseract without PaddleOCR fallback.
    Tesseract,
    /// PaddleOCR only.
    Paddleocr,
}

/// An override for Tesseract's set of language packs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TessdataChoice {
    /// Smaller models optimized for speed.
    Fast,
    /// Larger models optimized for accuracy.
    Best,
}

impl From<TessdataChoice> for TessdataModel {
    fn from(choice: TessdataChoice) -> Self {
        match choice {
            TessdataChoice::Fast => Self::Fast,
            TessdataChoice::Best => Self::Best,
        }
    }
}

/// Supported combinations of PaddleOCR model generation and size.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PaddleModel {
    /// PP-OCRv5 Mobile.
    V5Mobile,
    /// PP-OCRv5 Server.
    V5Server,
    /// PP-OCRv6 Tiny (reduced recognition dictionary).
    V6Tiny,
    /// PP-OCRv6 Small.
    V6Small,
    /// PP-OCRv6 Medium.
    V6Medium,
}

impl From<PaddleModel> for PaddleOcrConfig {
    fn from(model: PaddleModel) -> Self {
        let (version, tier) = match model {
            PaddleModel::V5Mobile => ("pp-ocrv5", "mobile"),
            PaddleModel::V5Server => ("pp-ocrv5", "server"),
            PaddleModel::V6Tiny => ("pp-ocrv6", "tiny"),
            PaddleModel::V6Small => ("pp-ocrv6", "small"),
            PaddleModel::V6Medium => ("pp-ocrv6", "medium"),
        };
        Self {
            model_version: version.to_owned(),
            model_tier: tier.to_owned(),
            ..Self::default()
        }
    }
}

/// App-owned choices for the OCR portion of extraction. Unset means Xberg's default.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OcrPreferences {
    /// Engine selection, independent of whether the source needs OCR.
    pub engine: OcrEngine,
    /// Ordered language codes. Empty leaves the default language unchanged.
    pub languages: Vec<String>,
    /// Optional Tesseract pack set.
    pub tessdata: Option<TessdataChoice>,
    /// Optional PaddleOCR model.
    pub paddle_model: Option<PaddleModel>,
    /// Check each page for sideways or upside-down text before OCR.
    pub detect_page_orientation: bool,
}

/// Invalid OCR preferences or unavailable upstream language capabilities.
#[derive(Debug, thiserror::Error)]
pub enum OcrPreferencesError {
    /// PaddleOCR takes one recognition language for a run.
    #[error("PaddleOCR only accepts one recognition language")]
    MultiplePaddleLanguages,
    /// A language isn't offered by the selected engine or pack set.
    #[error("OCR language {0} is not available for the selected engine and model")]
    UnsupportedLanguage(String),
    /// The same language was selected more than once.
    #[error("OCR language {0} is selected more than once")]
    DuplicateLanguage(String),
    /// The PaddleOCR backend could not report its capabilities.
    #[error("could not read PaddleOCR capabilities: {0}")]
    PaddleCapabilities(#[from] xberg::XbergError),
}

fn tessdata_languages(model: TessdataModel) -> BTreeSet<String> {
    TessdataManager::manifest_for(model)
        .into_iter()
        .map(|entry| {
            entry
                .relative_path
                .rsplit_once('/')
                .and_then(|(_, file)| file.strip_suffix(".traineddata"))
                .expect("Xberg tessdata manifest path names a traineddata file")
                .to_owned()
        })
        .collect()
}

fn paddle_languages(tessdata: &BTreeSet<String>) -> Result<BTreeSet<String>, OcrPreferencesError> {
    // Query support without running the backend or probing the model cache.
    // Use the same language IDs so the selection can carry between engines.
    let backend = PaddleOcrBackend::new()?;
    Ok(tessdata
        .iter()
        .filter(|id| backend.supports_language(id))
        .cloned()
        .collect())
}

/// Device-local OCR preferences and available language choices for the settings page.
#[derive(Debug, Serialize)]
pub struct OcrSettings {
    /// Saved preferences, without resolving upstream defaults.
    pub preferences: OcrPreferences,
    /// Languages available in either Tesseract pack set.
    pub tesseract_languages: BTreeSet<String>,
    /// Recognition languages supported by PaddleOCR, using the same language IDs.
    pub paddle_languages: BTreeSet<String>,
}

impl OcrSettings {
    /// Read the language catalog from Xberg without downloading any data.
    pub fn new(preferences: OcrPreferences) -> Result<Self, OcrPreferencesError> {
        let mut tesseract_languages = tessdata_languages(TessdataModel::Fast);
        tesseract_languages.extend(tessdata_languages(TessdataModel::Best));
        let paddle_languages = paddle_languages(&tesseract_languages)?;
        Ok(Self {
            preferences,
            tesseract_languages,
            paddle_languages,
        })
    }
}

impl OcrPreferences {
    /// Reject unsupported language selections before running any OCR or saving settings.
    pub fn validate(&self) -> Result<(), OcrPreferencesError> {
        if self.languages.is_empty() {
            return Ok(());
        }
        let available = if self.engine == OcrEngine::Paddleocr {
            if self.languages.len() > 1 {
                return Err(OcrPreferencesError::MultiplePaddleLanguages);
            }
            let backend = PaddleOcrBackend::new()?;
            return if backend.supports_language(&self.languages[0]) {
                Ok(())
            } else {
                Err(OcrPreferencesError::UnsupportedLanguage(
                    self.languages[0].clone(),
                ))
            };
        } else {
            tessdata_languages(self.tessdata.map(TessdataModel::from).unwrap_or_default())
        };
        let mut seen = BTreeSet::new();
        for id in &self.languages {
            if !available.contains(id) {
                return Err(OcrPreferencesError::UnsupportedLanguage(id.clone()));
            }
            if !seen.insert(id) {
                return Err(OcrPreferencesError::DuplicateLanguage(id.clone()));
            }
        }
        Ok(())
    }

    pub(crate) fn config(&self) -> OcrConfig {
        let mut config = OcrConfig {
            // Explicit false would also disable Xberg's default orientation retry.
            auto_rotate: self.detect_page_orientation.then_some(true),
            ..OcrConfig::default()
        };
        if !self.languages.is_empty() {
            config.language.clone_from(&self.languages);
        }
        if self.engine != OcrEngine::Paddleocr {
            config.tessdata_model = self.tessdata.map(TessdataModel::from);
        }
        if self.engine != OcrEngine::Tesseract {
            config.paddle_ocr_settings = self.paddle_model.map(PaddleOcrConfig::from);
        }
        match self.engine {
            OcrEngine::Automatic => {}
            OcrEngine::Paddleocr => config.backend = "paddleocr".to_owned(),
            OcrEngine::Tesseract => {
                // The default `tesseract` backend name alone still enables
                // Xberg's PDF fallback. A single stage makes the choice explicit.
                #[allow(deprecated)]
                let stage = OcrPipelineStage {
                    backend: config.backend.clone(),
                    priority: 100,
                    language: None,
                    tesseract_config: None,
                    paddle_ocr_config: None,
                    paddle_ocr_settings: None,
                    vlm_config: None,
                    backend_options: None,
                };
                config.pipeline = Some(OcrPipelineConfig {
                    stages: vec![stage],
                    quality_thresholds: Default::default(),
                });
                config.image_paddle_fallback = false;
            }
        }
        config
    }
}
