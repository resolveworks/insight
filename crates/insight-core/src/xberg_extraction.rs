//! Xberg-backed extraction of one document's stored bytes.
//!
//! This is the extractor qualification entry point, not a parser the pipeline
//! routes through yet: it hands the bytes that were stored, plus the imported
//! basename, to Xberg with the import profile and projects the result onto
//! app-owned evidence. MuPDF stays the active parser until the evidence and
//! the packaged build are qualified.

use std::ops::Range;

use xberg::{
    ExtractInput, ExtractInputKind, ExtractionConfig, ExtractionMethod, ImageExtractionConfig,
    OcrStrategy, OutputFormat, PageConfig, PageUnitType,
};

/// The kind of unit a paginated document is divided into.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnitKind {
    /// A document page.
    Page,
    /// A presentation slide.
    Slide,
    /// A spreadsheet sheet.
    Sheet,
}

impl UnitKind {
    /// The unit's name, for error messages.
    fn label(self) -> &'static str {
        match self {
            Self::Page => "page",
            Self::Slide => "slide",
            Self::Sheet => "sheet",
        }
    }
}

/// The units a document is divided into, as the extractor reports them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnitSet {
    /// What the units are.
    pub kind: UnitKind,
    /// How many units the document has, whether or not each kept a text range.
    pub total: u32,
}

/// One unit's text, as a byte range into [`Evidence::text`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Location {
    /// 1-based unit number.
    pub number: u32,
    /// Half-open UTF-8 byte range into [`Evidence::text`].
    pub byte_range: Range<usize>,
}

/// One image the extractor returned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Figure {
    /// The encoded image, exactly as the extractor produced it.
    pub bytes: Vec<u8>,
    /// The image format the extractor reports for `bytes` (for example `png`).
    pub format: String,
    /// The 1-based page, slide or sheet the extractor places the image on.
    ///
    /// The placement is the extractor's own: the unit whose page content lists
    /// this image in its image indices, or, for the presentations that leave
    /// those indices empty, the page number the image itself carries.
    ///
    /// `None` is a document-level image: an input that is itself an image, an
    /// image the extractor places nowhere, or the EPUB cover it numbers `0`.
    pub unit: Option<u32>,
}

/// A non-fatal warning raised while extracting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Warning {
    /// The pipeline stage or feature that raised the warning.
    pub source: String,
    /// What went wrong.
    pub message: String,
}

/// One unit whose OCR failed while the rest of the document was extracted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OcrFailure {
    /// 1-based unit number.
    pub unit: u32,
    /// The OCR backend's error text.
    pub error: String,
    /// Whether the unit's content was retained or recovered another way.
    pub recovered: bool,
}

/// How the extracted text was produced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    /// The source format carried its own text.
    Native,
    /// The text came from OCR.
    Ocr,
    /// The text came from native extraction on some units and OCR on others.
    Mixed,
}

/// What the extractor reported about the evidence it produced.
///
/// These describe the document's extraction, not the state of a local job: a
/// readable passage and a warning that other units could not be read are both
/// true at once.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Diagnostics {
    /// How the text was produced, when the extractor can tell.
    pub method: Option<Method>,
    /// Non-fatal warnings from the extraction pipeline.
    pub warnings: Vec<Warning>,
    /// Units whose OCR failed.
    pub ocr_failures: Vec<OcrFailure>,
}

/// The evidence one document's bytes yield.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Evidence {
    /// The MIME type the extractor detected for the bytes.
    pub mime: String,
    /// The document's text, verbatim.
    pub text: String,
    /// The units the document is divided into, when it is paginated at all.
    pub units: Option<UnitSet>,
    /// The units that kept a text range.
    ///
    /// A unit can be counted by [`UnitSet::total`] and still have no location;
    /// such a unit's text is never guessed.
    pub locations: Vec<Location>,
    /// The images the extractor returned, in document order.
    ///
    /// One entry per occurrence: bytes that appear on two pages are two
    /// figures, each with the unit it appears on.
    pub figures: Vec<Figure>,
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

    /// A reported location is not a byte range of the extracted text.
    #[error(
        "extractor reported {unit} {number} as bytes {start}..{end}, which is not a range of the {len}-byte text"
    )]
    Location {
        /// The kind of unit whose range is invalid.
        unit: &'static str,
        /// The invalid unit's number.
        number: u32,
        /// The reported start byte.
        start: usize,
        /// The reported end byte.
        end: usize,
        /// The extracted text's length in bytes.
        len: usize,
    },

    /// A page content names an image the document's images do not have.
    #[error("extractor placed an image at index {index} of the {count} it returned")]
    Figure {
        /// The index the page content names.
        index: u32,
        /// How many images the document returned.
        count: usize,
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
/// The profile requests plain text, per-unit tracking, automatic local OCR with
/// the embedded English model, and image bytes without Markdown placeholders,
/// base64 copies or full-page rasters. Extraction is uncached and strict.
///
/// One input must yield exactly one document, and a document with no text is a
/// successful extraction of a blank source, not a failure. Any per-input error
/// the extractor records in its envelope is returned as an error.
pub async fn extract(source: Vec<u8>, basename: &str) -> Result<Evidence, ExtractionError> {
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

    evidence(documents.remove(0))
}

/// The extraction profile the import pipeline is planned around.
fn profile() -> ExtractionConfig {
    ExtractionConfig {
        use_cache: false,
        strict_parse: true,
        output_format: OutputFormat::Plain,
        // An `ocr` block opts scanned units into OCR and keeps its thresholds;
        // `Auto` sends only units whose native text fails the quality gate.
        ocr: Some(xberg::OcrConfig::default()),
        ocr_strategy: OcrStrategy::Auto,
        pages: Some(PageConfig {
            extract_pages: true,
            ..Default::default()
        }),
        images: Some(ImageExtractionConfig {
            inject_placeholders: false,
            include_data_base64: false,
            include_page_rasters: false,
            ..Default::default()
        }),
        ..Default::default()
    }
}

/// Project one extracted document onto the app-owned evidence.
fn evidence(document: xberg::ExtractedDocument) -> Result<Evidence, ExtractionError> {
    let mime = document.mime_type.to_string();
    let (units, locations) = units_and_locations(&document, &document.content)?;
    let figures = figures(&document)?;
    let diagnostics = Diagnostics {
        method: document.extraction_method.map(method),
        warnings: document
            .processing_warnings
            .iter()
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
                unit: failure.page,
                error: failure.error.clone(),
                recovered: failure.recovered,
            })
            .collect(),
    };
    Ok(Evidence {
        mime,
        text: document.content,
        units,
        locations,
        figures,
        diagnostics,
    })
}

/// The document's units and the text range of each unit that kept one.
fn units_and_locations(
    document: &xberg::ExtractedDocument,
    text: &str,
) -> Result<(Option<UnitSet>, Vec<Location>), ExtractionError> {
    let Some(structure) = document.metadata.pages.as_ref() else {
        return Ok((None, Vec::new()));
    };
    let units = UnitSet {
        kind: unit_kind(structure.unit_type),
        total: structure.total_count,
    };
    let boundaries = structure.boundaries.as_deref().unwrap_or_default();
    let mut locations = Vec::with_capacity(boundaries.len());
    for boundary in boundaries {
        let byte_range = boundary.byte_start..boundary.byte_end;
        if byte_range.start > byte_range.end
            || !text.is_char_boundary(byte_range.start)
            || !text.is_char_boundary(byte_range.end)
        {
            return Err(ExtractionError::Location {
                unit: units.kind.label(),
                number: boundary.page_number,
                start: byte_range.start,
                end: byte_range.end,
                len: text.len(),
            });
        }
        locations.push(Location {
            number: boundary.page_number,
            byte_range,
        });
    }
    Ok((Some(units), locations))
}

/// The images the extractor returned, as ordered occurrences with their unit.
///
/// One entry per image the extractor returned, in the order it returned them:
/// bytes that appear on two units are two entries, not one. An occurrence is
/// placed on the unit whose page content lists it in `image_indices`, which is
/// the extractor's own per-unit statement of what that unit holds; a
/// presentation's page contents leave those indices empty and only number the
/// image itself, so that page number places it. An occurrence neither places is
/// document-level.
///
/// Units are 1-based, so the `0` the EPUB extractor numbers its cover image
/// with is a document-level placement, not a page.
fn figures(document: &xberg::ExtractedDocument) -> Result<Vec<Figure>, ExtractionError> {
    let images = document.images.as_deref().unwrap_or_default();
    let mut listed = vec![None; images.len()];
    for page in document.pages.as_deref().unwrap_or_default() {
        for &index in &page.image_indices {
            let Some(unit) = listed.get_mut(index as usize) else {
                return Err(ExtractionError::Figure {
                    index,
                    count: images.len(),
                });
            };
            *unit = Some(page.page_number);
        }
    }

    Ok(images
        .iter()
        .zip(listed)
        .map(|(image, listed)| Figure {
            bytes: image.data.to_vec(),
            format: image.format.to_string(),
            unit: listed.or(image.page_number).filter(|unit| *unit > 0),
        })
        .collect())
}

/// The unit kind of a paginated document.
fn unit_kind(unit_type: PageUnitType) -> UnitKind {
    match unit_type {
        PageUnitType::Page => UnitKind::Page,
        PageUnitType::Slide => UnitKind::Slide,
        PageUnitType::Sheet => UnitKind::Sheet,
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
