//! Xberg extractor qualification: the evidence the pinned extractor returns for
//! a document's stored bytes, through [`insight_core::xberg_extraction`].
//!
//! Every assertion is about what a caller receives: the text, the byte ranges
//! into it, the image bytes and their units, and the diagnostics. The fixtures
//! are the ones the MuPDF parser already uses, plus a scan, a mixed native/scan
//! document, a plain text file and an image.
//!
//! `scanned.pdf` is a US letter page holding one rendered line of text and no
//! text layer; `mixed.pdf` is `text.pdf`'s page followed by `scanned.pdf`'s;
//! `image.png` is the same line rendered straight to a PNG. They were generated
//! with PIL, `img2pdf` and `qpdf`, so they carry no authorship or service of
//! their own.

use insight_core::xberg_extraction::{
    extract, ExtractionError, Location, Method, UnitKind, UnitSet,
};

const TEXT_PDF: &[u8] = include_bytes!("fixtures/text.pdf");
const BLANK_PDF: &[u8] = include_bytes!("fixtures/blank.pdf");
const RESOURCE_PDF: &[u8] = include_bytes!("fixtures/resource.pdf");
/// Type 3 font with custom `/Differences` glyph names: only the font's
/// `/ToUnicode` CMap yields real text.
const TYPE3_PDF: &[u8] = include_bytes!("fixtures/type3.pdf");
/// Minimal OOXML packages: `_rels/.rels` plus one document part each.
const OFFICE_DOCX: &[u8] = include_bytes!("fixtures/office.docx");
const OFFICE_XLSX: &[u8] = include_bytes!("fixtures/office.xlsx");
const OFFICE_PPTX: &[u8] = include_bytes!("fixtures/office.pptx");
/// A US letter page holding one rendered line of text and no text layer.
const SCANNED_PDF: &[u8] = include_bytes!("fixtures/scanned.pdf");
/// `text.pdf`'s page followed by `scanned.pdf`'s page.
const MIXED_PDF: &[u8] = include_bytes!("fixtures/mixed.pdf");
const NOTE_TXT: &[u8] = include_bytes!("fixtures/note.txt");
/// The same scan-like line of text as `scanned.pdf`, as a standalone PNG.
const IMAGE_PNG: &[u8] = include_bytes!("fixtures/image.png");

/// The text one location selects.
fn text_at<'a>(text: &'a str, location: &Location) -> &'a str {
    &text[location.byte_range.clone()]
}

#[tokio::test]
async fn digital_pdf_keeps_its_text_and_page_range() {
    let evidence = extract(TEXT_PDF.to_vec(), "text.pdf").await.unwrap();

    assert_eq!(evidence.mime, "application/pdf");
    assert_eq!(
        evidence.units,
        Some(UnitSet {
            kind: UnitKind::Page,
            total: 1,
        })
    );
    assert_eq!(evidence.diagnostics.method, Some(Method::Native));
    assert_eq!(
        evidence.text,
        "This is a test document with enough characters to count as digital"
    );

    assert_eq!(evidence.locations.len(), 1);
    let page = &evidence.locations[0];
    assert_eq!(page.number, 1);
    assert_eq!(
        text_at(&evidence.text, page),
        "This is a test document with enough characters to count as digital",
        "the page's range selects the document's text"
    );

    assert!(evidence.figures.is_empty());
    assert!(evidence.diagnostics.ocr_failures.is_empty());
}

#[tokio::test]
async fn blank_pdf_succeeds_without_inventing_content_or_locations() {
    let evidence = extract(BLANK_PDF.to_vec(), "blank.pdf").await.unwrap();

    assert_eq!(evidence.mime, "application/pdf");
    assert_eq!(
        evidence.units,
        Some(UnitSet {
            kind: UnitKind::Page,
            total: 1,
        }),
        "a blank page is still a page"
    );
    assert_eq!(evidence.text, "");
    assert_eq!(
        evidence.locations,
        vec![Location {
            number: 1,
            byte_range: 0..0,
        }],
        "the blank page keeps an empty range, not a invented passage"
    );
    assert!(evidence.figures.is_empty());
}

#[tokio::test]
async fn type3_pdf_text_comes_from_the_font_unicode_map() {
    let evidence = extract(TYPE3_PDF.to_vec(), "type3.pdf").await.unwrap();

    assert_eq!(evidence.diagnostics.method, Some(Method::Native));
    assert_eq!(evidence.text.trim(), "Search for evidence");

    assert_eq!(evidence.locations.len(), 1);
    let page = &evidence.locations[0];
    assert_eq!(text_at(&evidence.text, page), evidence.text);
}

#[tokio::test]
async fn resource_pdf_returns_the_embedded_image_verbatim() {
    let evidence = extract(RESOURCE_PDF.to_vec(), "resource.pdf")
        .await
        .unwrap();

    assert_eq!(evidence.diagnostics.method, Some(Method::Native));
    let page = evidence.locations.first().expect("the page keeps a range");
    let page_text = text_at(&evidence.text, page);
    assert!(
        page_text.contains("Figure evidence follows."),
        "{page_text}"
    );
    assert!(
        page_text.contains("This is a test document with an image."),
        "{page_text}"
    );

    assert_eq!(evidence.figures.len(), 1);
    let figure = &evidence.figures[0];
    assert_eq!(figure.format, "jpeg");
    assert_eq!(figure.unit, Some(1), "the image belongs to the one page");
    assert!(
        figure.bytes.starts_with(&[0xff, 0xd8, 0xff]),
        "the figure is a JPEG container"
    );
    assert!(
        RESOURCE_PDF
            .windows(figure.bytes.len())
            .any(|window| window == figure.bytes),
        "the figure's bytes are the source's encoded image, not a re-encode"
    );
}

#[tokio::test]
async fn office_documents_keep_their_text_and_units() {
    let docx = extract(OFFICE_DOCX.to_vec(), "office.docx").await.unwrap();
    assert_eq!(docx.diagnostics.method, Some(Method::Native));
    assert_eq!(
        docx.units,
        Some(UnitSet {
            kind: UnitKind::Page,
            total: 1,
        })
    );
    assert!(
        docx.text
            .contains("The quarterly report explains revenue growth."),
        "{}",
        docx.text
    );
    assert!(
        docx.text.contains("Second paragraph of the memo."),
        "{}",
        docx.text
    );
    let page = docx.locations.first().expect("the page keeps a range");
    assert!(text_at(&docx.text, page).contains("quarterly report"));

    let pptx = extract(OFFICE_PPTX.to_vec(), "office.pptx").await.unwrap();
    assert_eq!(pptx.diagnostics.method, Some(Method::Native));
    assert_eq!(
        pptx.units,
        Some(UnitSet {
            kind: UnitKind::Slide,
            total: 1,
        })
    );
    assert!(
        pptx.text.contains("Findings from the field"),
        "{}",
        pptx.text
    );
    let slide = pptx.locations.first().expect("the slide keeps a range");
    assert_eq!(slide.number, 1);
    assert!(text_at(&pptx.text, slide).contains("Findings from the field"));
}

#[tokio::test]
async fn spreadsheet_text_arrives_without_inventing_a_sheet_location() {
    let evidence = extract(OFFICE_XLSX.to_vec(), "office.xlsx").await.unwrap();

    assert_eq!(evidence.diagnostics.method, Some(Method::Native));
    for expected in ["Region", "Revenue", "North", "1250"] {
        assert!(evidence.text.contains(expected), "{}", evidence.text);
    }

    // Xberg names the sheet on the page content but describes no page
    // structure for a workbook, so there is no unit and no byte range to
    // report. The cell text is retained; the sheet label is not invented.
    assert_eq!(evidence.units, None);
    assert!(evidence.locations.is_empty());
}

#[tokio::test]
async fn plain_text_has_no_invented_page() {
    let evidence = extract(NOTE_TXT.to_vec(), "note.txt").await.unwrap();

    assert_eq!(evidence.mime, "text/plain");
    assert_eq!(
        evidence.text,
        "first line of the note\nsecond line of the note"
    );
    assert_eq!(evidence.diagnostics.method, Some(Method::Native));
    assert_eq!(evidence.units, None);
    assert!(evidence.locations.is_empty(), "a text file has no page 1");
}

#[tokio::test]
async fn scanned_pdf_is_read_by_the_english_ocr() {
    let evidence = extract(SCANNED_PDF.to_vec(), "scanned.pdf").await.unwrap();

    assert_eq!(evidence.mime, "application/pdf");
    assert_eq!(
        evidence.diagnostics.method,
        Some(Method::Ocr),
        "the page has no text layer"
    );
    assert_eq!(
        evidence.units,
        Some(UnitSet {
            kind: UnitKind::Page,
            total: 1,
        })
    );
    assert!(
        evidence
            .text
            .contains("The scanned quarterly report explains revenue growth."),
        "{}",
        evidence.text
    );
    assert!(
        evidence
            .text
            .contains("Search for evidence in the scanned attachment."),
        "{}",
        evidence.text
    );

    let page = evidence.locations.first().expect("the page keeps a range");
    assert_eq!(page.number, 1);
    assert!(text_at(&evidence.text, page).contains("scanned quarterly report"));

    assert_eq!(evidence.figures.len(), 1);
    assert_eq!(evidence.figures[0].unit, Some(1));
    assert!(evidence.diagnostics.ocr_failures.is_empty());
}

#[tokio::test]
async fn mixed_pdf_keeps_the_native_and_the_ocr_page_apart() {
    let evidence = extract(MIXED_PDF.to_vec(), "mixed.pdf").await.unwrap();

    assert_eq!(evidence.diagnostics.method, Some(Method::Mixed));
    assert_eq!(
        evidence.units,
        Some(UnitSet {
            kind: UnitKind::Page,
            total: 2,
        })
    );
    assert_eq!(evidence.locations.len(), 2);

    let [first, second] = evidence.locations.as_slice() else {
        panic!("two pages, two ranges");
    };
    assert_eq!(first.number, 1);
    assert_eq!(
        text_at(&evidence.text, first),
        "This is a test document with enough characters to count as digital"
    );
    assert_eq!(second.number, 2);
    assert!(
        text_at(&evidence.text, second).contains("The scanned quarterly report"),
        "{}",
        text_at(&evidence.text, second)
    );

    assert_eq!(evidence.figures.len(), 1);
    assert_eq!(
        evidence.figures[0].unit,
        Some(2),
        "the scan's image belongs to the OCR'd page"
    );
}

#[tokio::test]
async fn image_is_read_by_the_english_ocr() {
    let evidence = extract(IMAGE_PNG.to_vec(), "image.png").await.unwrap();

    assert_eq!(evidence.mime, "image/png");
    assert_eq!(evidence.diagnostics.method, Some(Method::Ocr));
    assert!(
        evidence
            .text
            .contains("The scanned quarterly report explains revenue growth."),
        "{}",
        evidence.text
    );

    // An image is not a page: nothing about it is numbered.
    assert_eq!(evidence.units, None);
    assert!(evidence.locations.is_empty());

    assert_eq!(evidence.figures.len(), 1);
    let figure = &evidence.figures[0];
    assert_eq!(
        figure.bytes, IMAGE_PNG,
        "the input image comes back as the document's own image"
    );
    assert_eq!(figure.unit, None, "an image input has no page to belong to");
}

#[tokio::test]
async fn extraction_warnings_stay_visible_with_the_text() {
    let evidence = extract(TEXT_PDF.to_vec(), "text.pdf").await.unwrap();

    let warning = evidence
        .diagnostics
        .warnings
        .iter()
        .find(|warning| warning.source == "ocr")
        .unwrap_or_else(|| panic!("no OCR warning: {:?}", evidence.diagnostics.warnings));
    assert!(
        warning.message.contains("language check"),
        "the warning keeps the extractor's message: {}",
        warning.message
    );
    assert!(
        !evidence.text.is_empty(),
        "a warning about one check does not discard usable text"
    );
}

#[tokio::test]
async fn an_empty_input_is_an_error_not_a_blank_document() {
    let error = extract(Vec::new(), "empty.pdf").await.unwrap_err();

    let ExtractionError::Failed { basename, .. } = &error else {
        panic!("an empty input must fail: {error:?}");
    };
    assert_eq!(basename, "empty.pdf");
    assert!(
        error.to_string().contains("empty.pdf"),
        "the error names the document: {error}"
    );
}

#[tokio::test]
async fn undecodable_bytes_are_an_error() {
    let error = extract(b"not a document at all".to_vec(), "broken.pdf")
        .await
        .unwrap_err();

    assert!(
        matches!(error, ExtractionError::Failed { .. }),
        "a parser failure is an error, not an empty document: {error:?}"
    );
}
