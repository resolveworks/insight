//! The one extraction profile: stored bytes plus the imported basename in,
//! app-owned evidence out.
//!
//! [`extract`] calls Xberg directly with the profile the app ships. There is no
//! subprocess, no format router and no second extraction path: a document's
//! stored bytes are handed over exactly as they were stored, together with the
//! basename it was imported under, and the result is projected onto the small
//! evidence projection the rest of the app stores and reads.
//!
//! The evidence is an input to storage, not a second database: the text, the
//! figures it returned and what could not be read.
//!
//! # What this build accepts
//!
//! - The supported import surface is what the pinned Xberg feature set can
//!   extract: PDF, Office and Excel documents, plain text and images, with the
//!   embedded English OCR model. Scanned documents in other languages are not
//!   OCR'd, and a source Xberg cannot handle is reported as a `Failed` result
//!   for that file rather than as an empty document.
//! - [`MAX_ORIGINAL_BYTES`] bounds one original. The bound is checked from the
//!   stored length before any bytes are materialized for the extractor, and an
//!   over-large original is a visible per-file outcome, never a truncated
//!   success.
//! - Xberg's own output can be incomplete in ways this build reports instead of
//!   repairing: a warning about what could not be read is carried as a
//!   diagnostic alongside the text that was read.
//! - milli indexes at most 65,536 token positions per field. That caps *search
//!   coverage*, not what is stored or read: a document's whole evidence text
//!   stays readable and findable, and is reported as partially indexed.

use serde::{Deserialize, Serialize};
use xberg::{
    ExtractInput, ExtractInputKind, ExtractionConfig, ExtractionMethod, ImageExtractionConfig,
    OcrStrategy, OutputFormat,
};

/// Largest original, in bytes, this build stores and hands to the extractor.
///
/// The bound is checked before any bytes are materialized: an import reports a
/// per-file outcome for a larger file, and an extraction of an already-stored
/// larger original records a visible `Failed` result instead of running.
pub const MAX_ORIGINAL_BYTES: u64 = 512 * 1024 * 1024;

/// The file extensions this build's extractor actually handles.
///
/// Xberg's [`xberg::list_supported_formats`] intersects its format table with
/// the document extractors registered in the linked build, so this is the
/// import surface of *this* binary and its feature set, not a list maintained
/// here: a format whose extractor is not compiled in is absent, and one added
/// by a future feature appears without an edit.
///
/// Extensions are lowercase and without the dot, sorted and unique. A file
/// whose extension is absent can still be stored: acceptance depends on the
/// bytes, and an unsupported input is a per-file `Failed` extraction, never a
/// truncated success.
pub fn supported_extensions() -> Vec<String> {
    let mut extensions: Vec<String> = xberg::list_supported_formats()
        .into_iter()
        .map(|format| format.extension.to_ascii_lowercase())
        .collect();
    extensions.sort_unstable();
    extensions.dedup();
    extensions
}

/// One image the extractor returned, before it is stored as a blob.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractedFigure {
    /// The encoded image, exactly as the extractor produced it.
    pub bytes: Vec<u8>,
    /// The image's media type (for example `image/png`).
    pub mime: String,
}

/// A non-fatal warning raised while extracting.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Warning {
    /// The pipeline stage or feature that raised the warning.
    pub source: String,
    /// What went wrong.
    pub message: String,
}

/// One page whose OCR failed while the rest of the document was extracted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OcrFailure {
    /// 1-based page number in the source document.
    pub page: u32,
    /// The OCR backend's error text.
    pub error: String,
    /// Whether the page's content was retained or recovered another way.
    pub recovered: bool,
}

/// How the extracted text was produced.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Method {
    /// The source format carried its own text.
    Native,
    /// The text came from OCR.
    Ocr,
    /// Some content came from native text extraction, others from OCR.
    Mixed,
}

/// What the extractor reported about the evidence it produced.
///
/// These describe the document's extraction, not the state of a local job: a
/// readable passage and a warning that other pages could not be read are both
/// true at once.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Diagnostics {
    /// How the text was produced, when the extractor can tell.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method: Option<Method>,
    /// Non-fatal warnings from the extraction pipeline.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<Warning>,
    /// Pages whose OCR failed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ocr_failures: Vec<OcrFailure>,
}

/// What one document's stored bytes yield, before the figures are stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Extraction {
    /// The MIME type the extractor detected for the bytes.
    pub mime: String,
    /// The canonical extracted Markdown, unchanged from the extractor.
    pub text: String,
    /// The images the extractor returned, in occurrence order: bytes that
    /// appear twice are two figures.
    pub figures: Vec<ExtractedFigure>,
    /// How the text was produced and what could not be read.
    pub diagnostics: Diagnostics,
}

/// One per-input failure the extractor recorded in its envelope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportedError {
    /// The extractor's stable numeric error code.
    pub code: u32,
    /// The extractor's stable error kind.
    pub kind: String,
    /// Human-readable description of the failure.
    pub message: String,
}

/// Why an input could not be extracted.
///
/// This is a verdict about the file, not about the local job that ran it: a
/// storage failure is an operational error and is never recorded as one of
/// these.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureKind {
    /// The input is larger than [`MAX_ORIGINAL_BYTES`].
    TooLarge,
    /// The extractor does not handle this input.
    Unsupported,
    /// The input could not be read as a document.
    Corrupt,
    /// Extraction failed for another reason.
    Extractor,
}

impl FailureKind {
    /// The failure's name, for messages.
    pub fn label(self) -> &'static str {
        match self {
            Self::TooLarge => "too_large",
            Self::Unsupported => "unsupported",
            Self::Corrupt => "corrupt",
            Self::Extractor => "extractor",
        }
    }
}

/// Errors from [`extract`].
#[derive(Debug, thiserror::Error)]
pub enum ExtractionError {
    /// The extraction operation itself could not run or failed the input.
    #[error("extracting {basename} failed: {source}")]
    Failed {
        /// The imported basename of the document being extracted.
        basename: String,
        /// The extractor's error.
        #[source]
        source: xberg::XbergError,
    },

    /// The extractor reported per-input errors instead of a document.
    #[error("extracting {basename} reported {} error(s)", .errors.len())]
    Reported {
        /// The imported basename of the document being extracted.
        basename: String,
        /// The failures the envelope carried.
        errors: Vec<ReportedError>,
    },

    /// The envelope did not carry exactly one document.
    #[error("extracting {basename} produced {found} documents, expected exactly 1")]
    Documents {
        /// The imported basename of the document being extracted.
        basename: String,
        /// How many documents the envelope carried.
        found: usize,
    },
}

impl ExtractionError {
    /// The verdict this error is about the input.
    pub fn failure_kind(&self) -> FailureKind {
        match self {
            Self::Failed { source, .. } => match source {
                xberg::XbergError::UnsupportedFormat(_)
                | xberg::XbergError::MissingDependency(_) => FailureKind::Unsupported,
                xberg::XbergError::Parsing { .. }
                | xberg::XbergError::Validation { .. }
                | xberg::XbergError::ImageProcessing { .. }
                | xberg::XbergError::Security { .. } => FailureKind::Corrupt,
                _ => FailureKind::Extractor,
            },
            Self::Reported { .. } | Self::Documents { .. } => FailureKind::Extractor,
        }
    }
}

/// Extract `source`, the stored bytes of a document imported as `basename`.
///
/// `source` is moved into the extractor rather than copied, so a caller holding
/// a document's bytes hands them over once.
///
/// `basename` only names the file: the extractor detects the format from the
/// bytes and the name, and never reads a path or a URL.
///
/// The profile requests canonical Markdown, automatic local OCR with the
/// embedded English model, and image references plus their bytes, without
/// base64 copies or full-page rasters. Extraction is uncached and strict.
///
/// One input must yield exactly one document, and a document with no text is a
/// successful extraction of a blank source, not a failure. Any per-input error
/// the extractor records in its envelope is returned as an error.
pub async fn extract(source: Vec<u8>, basename: &str) -> Result<Extraction, ExtractionError> {
    let input = ExtractInput {
        kind: ExtractInputKind::Bytes,
        bytes: Some(source),
        filename: Some(basename.to_owned()),
        ..Default::default()
    };

    let envelope =
        xberg::extract(input, &profile())
            .await
            .map_err(|source| ExtractionError::Failed {
                basename: basename.to_owned(),
                source,
            })?;

    if !envelope.errors.is_empty() {
        return Err(ExtractionError::Reported {
            basename: basename.to_owned(),
            errors: envelope
                .errors
                .iter()
                .map(|error| ReportedError {
                    code: error.code,
                    kind: error.error_type.clone(),
                    message: error.message.clone(),
                })
                .collect(),
        });
    }

    let mut documents = envelope.results;
    if documents.len() != 1 {
        return Err(ExtractionError::Documents {
            basename: basename.to_owned(),
            found: documents.len(),
        });
    }

    Ok(project(documents.remove(0)))
}

/// Parser identity and the extraction configuration this build uses.
pub fn provenance() -> serde_json::Value {
    serde_json::json!({
        "identity": "xberg",
        "version": "1.5.5+a4a72defc89a2a2cc38e9e9c2c58fa1fac7b0bc1",
        "configuration": profile(),
    })
}

/// The extraction profile this build ships.
fn profile() -> ExtractionConfig {
    ExtractionConfig {
        use_cache: false,
        strict_parse: true,
        output_format: OutputFormat::Markdown,
        // An `ocr` block opts scanned pages into OCR and keeps its thresholds;
        // `Auto` sends only pages whose native text fails the quality gate.
        ocr: Some(xberg::OcrConfig::default()),
        ocr_strategy: OcrStrategy::Auto,
        images: Some(ImageExtractionConfig {
            inject_placeholders: true,
            include_data_base64: false,
            include_page_rasters: false,
            ..Default::default()
        }),
        ..Default::default()
    }
}

/// Project one extracted document onto the app-owned evidence.
fn project(document: xberg::ExtractedDocument) -> Extraction {
    let mime = document.mime_type.to_string();
    let figures = figures(&document);
    let diagnostics = Diagnostics {
        method: document.extraction_method.map(method),
        warnings: document
            .processing_warnings
            .iter()
            // Page-range reconciliation does not describe the content we retain.
            .filter(|warning| warning.source != "page_boundaries")
            .map(|warning| Warning {
                source: warning.source.to_string(),
                message: warning.message.to_string(),
            })
            .collect(),
        ocr_failures: document
            .ocr_page_failures
            .as_deref()
            .unwrap_or_default()
            .iter()
            .map(|failure| OcrFailure {
                page: failure.page,
                error: failure.error.clone(),
                recovered: failure.recovered,
            })
            .collect(),
    };
    Extraction {
        mime,
        text: document.content,
        figures,
        diagnostics,
    }
}

/// The images the extractor returned, as ordered occurrences.
///
/// One entry per image the extractor returned, in the order it returned them:
/// bytes that appear twice are two entries, not one.
fn figures(document: &xberg::ExtractedDocument) -> Vec<ExtractedFigure> {
    document
        .images
        .as_deref()
        .unwrap_or_default()
        .iter()
        .map(|image| ExtractedFigure {
            bytes: image.data.to_vec(),
            mime: media_type(&image.format),
        })
        .collect()
}

/// The media type of an image the extractor returned.
///
/// The extractor reports the container it found; a format this build does not
/// name is still an image, so its type is not guessed any further than that.
fn media_type(format: &str) -> String {
    match format.to_ascii_lowercase().as_str() {
        "jpeg" | "jpg" => "image/jpeg".to_string(),
        "png" => "image/png".to_string(),
        "gif" => "image/gif".to_string(),
        "webp" => "image/webp".to_string(),
        "bmp" => "image/bmp".to_string(),
        "tiff" | "tif" => "image/tiff".to_string(),
        "jp2" | "jpeg2000" => "image/jp2".to_string(),
        "svg" => "image/svg+xml".to_string(),
        other => format!("image/{other}"),
    }
}

/// The extraction method of a document.
fn method(extraction_method: ExtractionMethod) -> Method {
    match extraction_method {
        ExtractionMethod::Native => Method::Native,
        ExtractionMethod::Ocr => Method::Ocr,
        ExtractionMethod::Mixed => Method::Mixed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failure_kinds_name_the_input_verdict() {
        let unsupported = ExtractionError::Failed {
            basename: "file.xyz".into(),
            source: xberg::XbergError::UnsupportedFormat("xyz".into()),
        };
        assert_eq!(unsupported.failure_kind(), FailureKind::Unsupported);

        let corrupt = ExtractionError::Failed {
            basename: "file.pdf".into(),
            source: xberg::XbergError::Parsing {
                message: "bad header".into(),
                source: None,
            },
        };
        assert_eq!(corrupt.failure_kind(), FailureKind::Corrupt);

        let reported = ExtractionError::Reported {
            basename: "file.pdf".into(),
            errors: Vec::new(),
        };
        assert_eq!(reported.failure_kind(), FailureKind::Extractor);
    }

    #[test]
    fn supported_extensions_report_this_build() {
        let extensions = supported_extensions();
        assert!(!extensions.is_empty());
        assert!(
            extensions.windows(2).all(|pair| pair[0] < pair[1]),
            "extensions are sorted and unique"
        );
        assert!(
            extensions.iter().all(|extension| extension
                .chars()
                .all(|character| character.is_ascii_alphanumeric())),
            "extensions carry no dot or separator"
        );
        for expected in [
            "pdf", "docx", "pptx", "xlsx", "txt", "md", "csv", "png", "jpg",
        ] {
            assert!(
                extensions.iter().any(|extension| extension == expected),
                "this build extracts {expected}: {extensions:?}"
            );
        }
    }

    #[test]
    fn figure_media_types_name_the_container() {
        assert_eq!(media_type("jpeg"), "image/jpeg");
        assert_eq!(media_type("PNG"), "image/png");
        assert_eq!(media_type("webp"), "image/webp");
        assert_eq!(media_type("jxl"), "image/jxl");
    }
}
