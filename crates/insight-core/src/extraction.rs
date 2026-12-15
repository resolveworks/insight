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
//!   extract: PDF, Office and Excel documents, plain text and images, with
//!   local OCR from device preferences. An unsupported input fails rather than
//!   publishing an empty document.
//! - Xberg's own output can be incomplete in ways this build reports instead of
//!   repairing: a warning about what could not be read is carried as a
//!   diagnostic alongside the text that was read.
//! - milli indexes at most 65,536 token positions per field. That caps *search
//!   coverage*, not what is stored or read: a document's whole evidence text
//!   stays readable and findable, and is reported as partially indexed.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;
use xberg::engine::seams::{ProgressEvent, ProgressSink};
use xberg::engine::Engine;
use xberg::{
    ExtractInput, ExtractInputKind, ExtractionConfig, ExtractionMethod, ImageExtractionConfig,
    OcrStrategy, OutputFormat, XbergError,
};

use crate::ocr::OcrPreferences;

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

/// One resource occurrence, in the order its blob is linked by the extraction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceMetadata {
    /// What this resource represents, for example `figure`.
    pub role: String,
    /// Media type of the linked bytes.
    pub mime: String,
    /// Local link target in the canonical Markdown, not a URL to fetch.
    pub href: String,
}

/// One resource before its bytes have been stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractedResource {
    /// How the extraction refers to this occurrence.
    pub metadata: ResourceMetadata,
    /// Unmodified bytes from the extractor.
    pub bytes: Vec<u8>,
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

impl Diagnostics {
    pub(crate) fn is_empty(&self) -> bool {
        self.method.is_none() && self.warnings.is_empty() && self.ocr_failures.is_empty()
    }
}

/// Describes how this run was requested, not which OCR engine ran after fallback.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParserProvenance {
    /// Parser implementation.
    pub name: String,
    /// Parser version linked into this build.
    pub version: String,
    /// Parser-specific settings are descriptive, never required to read evidence.
    pub settings: serde_json::Value,
}

impl ParserProvenance {
    fn xberg(ocr: &OcrPreferences) -> Self {
        Self {
            name: "xberg".to_owned(),
            version: "1.5.5".to_owned(),
            settings: serde_json::json!({"ocr": ocr}),
        }
    }

    /// Only expose an OCR recipe to the UI when this build understands it.
    pub(crate) fn requested_ocr(&self) -> Option<OcrPreferences> {
        OcrPreferences::deserialize(self.settings.get("ocr")?).ok()
    }
}

impl Default for ParserProvenance {
    fn default() -> Self {
        Self::xberg(&OcrPreferences::default())
    }
}

/// What one document's stored bytes yield, before the resources are stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Extraction {
    /// The parser and settings used for this run.
    pub parser: ParserProvenance,
    /// The MIME type the extractor detected for the bytes.
    pub mime: String,
    /// The canonical extracted Markdown, unchanged from the extractor.
    pub text: String,
    /// Ordered occurrences, even when two resources have identical bytes.
    pub resources: Vec<ExtractedResource>,
    /// How the text was produced and what could not be read.
    pub diagnostics: Diagnostics,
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
}

/// Extract `source`, the stored bytes of a document imported as `basename`.
///
/// `source` is moved into the extractor rather than copied, so a caller holding
/// a document's bytes hands them over once.
///
/// `basename` only names the file: the extractor detects the format from the
/// bytes and the name, and never reads a path or a URL.
///
/// The default profile requests canonical Markdown, automatic local OCR, and
/// image references plus their bytes, without base64 copies or full-page
/// rasters. Extraction is uncached and strict.
///
/// One input must yield exactly one document, and a document with no text is a
/// successful extraction of a blank source, not a failure.
pub async fn extract(source: Vec<u8>, basename: &str) -> Result<Extraction, ExtractionError> {
    extract_cancellable(
        source,
        basename,
        &OcrPreferences::default(),
        &CancellationToken::new(),
        None,
    )
    .await
}

/// Extract with the shared profile, forwarding cancellation and optionally
/// reporting completed OCR reads to a counter owned by this input.
///
/// Cancellation signals Xberg and awaits its result before returning an error.
/// Xberg's native workers can outlive that result; neither they nor the sink
/// hold any Insight storage handles.
pub(crate) async fn extract_cancellable(
    source: Vec<u8>,
    basename: &str,
    ocr: &OcrPreferences,
    cancel: &CancellationToken,
    pages_read: Option<Arc<AtomicUsize>>,
) -> Result<Extraction, ExtractionError> {
    let failure = |source| ExtractionError::Failed {
        basename: basename.to_owned(),
        source,
    };
    if cancel.is_cancelled() {
        return Err(failure(XbergError::Cancelled));
    }

    let builder = Engine::builder();
    let engine = match pages_read {
        Some(counter) => builder.with_progress_sink(Arc::new(OcrProgress(counter))),
        None => builder,
    }
    .build();
    let xberg_cancel = xberg::cancellation::CancellationToken::new();
    let config = ExtractionConfig {
        cancel_token: Some(xberg_cancel.clone()),
        ..profile(ocr)
    };
    let input = ExtractInput {
        kind: ExtractInputKind::Bytes,
        bytes: Some(source),
        filename: Some(basename.to_owned()),
        ..Default::default()
    };

    let job = engine.extract(input, &config);
    tokio::pin!(job);
    let envelope = tokio::select! {
        biased;
        _ = cancel.cancelled() => {
            xberg_cancel.cancel();
            let _ = job.await;
            return Err(failure(XbergError::Cancelled));
        }
        result = &mut job => result.map_err(failure)?,
    };

    // With this profile, pinned Xberg returns ExtractionResult::single for
    // Bytes and propagates failures through Err, not the batch error list.
    let mut documents = envelope.results;
    assert_eq!(
        documents.len(),
        1,
        "Xberg extract(Bytes) must return one document"
    );
    Ok(project(documents.remove(0), ParserProvenance::xberg(ocr)))
}

struct OcrProgress(Arc<AtomicUsize>);

impl ProgressSink for OcrProgress {
    fn emit(&self, _event: ProgressEvent) {}

    fn emit_ocr_page(
        &self,
        _page: usize,
        _total: usize,
        completed: usize,
        _backend: &str,
        _input_index: Option<usize>,
    ) {
        self.0.fetch_max(completed, Ordering::Relaxed);
    }
}

/// The common extraction profile with the job's OCR choices.
fn profile(ocr: &OcrPreferences) -> ExtractionConfig {
    ExtractionConfig {
        use_cache: false,
        strict_parse: true,
        output_format: OutputFormat::Markdown,
        // An `ocr` block opts scanned pages into OCR and keeps its thresholds;
        // `Auto` sends only pages whose native text fails the quality gate.
        ocr: Some(ocr.config()),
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
fn project(document: xberg::ExtractedDocument, parser: ParserProvenance) -> Extraction {
    let mime = document.mime_type.to_string();
    let resources = resources(&document);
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
        parser,
        mime,
        text: document.content,
        resources,
        diagnostics,
    }
}

/// Match Xberg's Markdown link targets, including the original format spelling.
fn resources(document: &xberg::ExtractedDocument) -> Vec<ExtractedResource> {
    document
        .images
        .as_deref()
        .unwrap_or_default()
        .iter()
        .enumerate()
        .map(|(index, image)| ExtractedResource {
            metadata: ResourceMetadata {
                role: "figure".into(),
                mime: media_type(&image.format),
                href: format!("image_{index}.{}", image.format),
            },
            bytes: image.data.to_vec(),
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

    #[tokio::test]
    async fn cancellable_extraction_rejects_an_already_cancelled_input() {
        let cancel = CancellationToken::new();
        cancel.cancel();
        let result = extract_cancellable(
            b"a note".to_vec(),
            "note.txt",
            &OcrPreferences::default(),
            &cancel,
            None,
        )
        .await;
        assert!(matches!(
            result,
            Err(ExtractionError::Failed {
                source: XbergError::Cancelled,
                ..
            })
        ));
    }

    #[tokio::test]
    async fn cancellable_extraction_does_not_invent_ocr_progress_for_native_text() {
        let input = b"A native text document.".to_vec();
        let pages_read = Arc::new(AtomicUsize::new(0));
        let output = extract_cancellable(
            input.clone(),
            "note.txt",
            &OcrPreferences::default(),
            &CancellationToken::new(),
            Some(Arc::clone(&pages_read)),
        )
        .await
        .unwrap();
        assert!(output.text.contains("A native text document."));
        assert_eq!(output, extract(input, "note.txt").await.unwrap());
        assert_eq!(pages_read.load(Ordering::Relaxed), 0);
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
    }

    #[test]
    fn figure_media_types_name_the_container() {
        assert_eq!(media_type("jpeg"), "image/jpeg");
        assert_eq!(media_type("PNG"), "image/png");
        assert_eq!(media_type("webp"), "image/webp");
        assert_eq!(media_type("jxl"), "image/jxl");
    }
}
