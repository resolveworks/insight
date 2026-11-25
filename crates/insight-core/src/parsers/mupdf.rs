//! Text extraction via MuPDF.
//!
//! Extracts per-page content as Markdown, one source unit per page. Text
//! blocks become escape-safe prose and image blocks become Markdown images
//! whose destination is the resource blob's hash. Non-paginated formats are
//! reflowed by MuPDF onto pages.

use std::collections::BTreeSet;

use anyhow::{Context, Result};
use iroh_blobs::Hash;
use mupdf::{
    text_page::TextBlockType, ColorParams, Colorspace, Device, Document, ImageFormat, Matrix,
    Pixmap, TextBlock, TextPageFlags,
};

use super::{ExtractedResource, Format, ParsedExtraction, Parser};
use crate::text::{Extraction, ParserId, SourceLocation, Unit};

/// Parser name recorded on extractions produced by this module.
const PARSER_NAME: &str = "mupdf";

/// Keep only text that can be seen, flatten hyphenated line breaks, and keep
/// image blocks so they can be linked from the Markdown.
///
/// `CLIP` drops glyphs entirely outside the page's clip path, which is how
/// off-page content ends up in extraction; `DEHYPHENATE` joins a line ending
/// in a hyphen with the next one instead of exposing `hyphen-` as a broken
/// token.
const EXTRACT_FLAGS: TextPageFlags = TextPageFlags::CLIP
    .union(TextPageFlags::DEHYPHENATE)
    .union(TextPageFlags::PRESERVE_IMAGES);

/// The formats MuPDF's bundled handlers accept.
const FORMATS: &[Format] = &[
    Format {
        mime: "application/pdf",
        extensions: &["pdf"],
    },
    Format {
        mime: "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        extensions: &["docx"],
    },
    Format {
        mime: "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        extensions: &["xlsx"],
    },
    Format {
        mime: "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        extensions: &["pptx"],
    },
    Format {
        mime: "application/epub+zip",
        extensions: &["epub"],
    },
    Format {
        mime: "text/html",
        extensions: &["html", "htm", "xhtml"],
    },
    Format {
        mime: "text/plain",
        extensions: &["txt", "md", "rst"],
    },
];

/// MuPDF text extraction backend.
///
/// One parser identity covers every format MuPDF handles.
pub struct MupdfParser;

impl Parser for MupdfParser {
    fn id(&self) -> ParserId {
        ParserId {
            name: PARSER_NAME.to_string(),
        }
    }

    fn formats(&self) -> &'static [Format] {
        FORMATS
    }

    fn extract(&self, format: &Format, source: &[u8]) -> Result<ParsedExtraction> {
        // MuPDF dispatches on this magic string; the format's first extension
        // names its handler (all of a format's extensions share one handler).
        let magic = format.extensions[0];
        let doc = Document::from_bytes(source, magic).context("Failed to parse source (MuPDF)")?;

        let page_count = doc.page_count().context("Failed to read page count")?;
        let page_count = usize::try_from(page_count)
            .with_context(|| format!("Source reported an invalid page count ({page_count})"))?;

        let mut markdown = String::new();
        let mut units = Vec::with_capacity(page_count);
        let mut resources = BTreeSet::new();
        let mut extracted_resources = Vec::new();

        for (index, page_number) in (0..page_count).enumerate() {
            let page_number = i32::try_from(page_number).context("Page index out of range")?;
            let page = doc
                .load_page(page_number)
                .with_context(|| format!("Failed to load page {}", index + 1))?;
            let text_page = page
                .to_text_page(EXTRACT_FLAGS)
                .with_context(|| format!("Failed to extract text from page {}", index + 1))?;

            let page_start = markdown.len();
            for block in text_page.blocks() {
                match block.r#type() {
                    TextBlockType::Text => append_text_block(&mut markdown, &block),
                    TextBlockType::Image => {
                        let png = image_png(&block).with_context(|| {
                            format!("Failed to extract image on page {}", index + 1)
                        })?;
                        let hash = Hash::new(&png);
                        if resources.insert(hash) {
                            extracted_resources.push(ExtractedResource {
                                bytes: png,
                                mime: "image/png",
                            });
                        }
                        if !markdown.is_empty() && !markdown.ends_with("\n\n") {
                            markdown.push('\n');
                        }
                        markdown.push_str("![](blob:");
                        markdown.push_str(&hash.to_string());
                        markdown.push_str(")\n\n");
                    }
                    _ => {}
                }
            }
            let mut spans = Vec::new();
            if markdown.len() > page_start {
                spans.push(page_start..markdown.len());
            }
            units.push(Unit {
                location: SourceLocation::Page(index + 1),
                spans,
            });
        }

        tracing::debug!(page_count, "Text extraction complete");

        Ok(ParsedExtraction {
            extraction: Extraction {
                parser: self.id(),
                markdown,
                units,
                resources,
            },
            resources: extracted_resources,
        })
    }
}

/// Append escaped Markdown prose for one MuPDF text block.
fn append_text_block(markdown: &mut String, block: &TextBlock) {
    let mut wrote_line = false;
    for line in block.lines() {
        let mut text = String::new();
        for character in line.chars() {
            if let Some(character) = character.char() {
                text.push(character);
            }
        }
        let text = text.trim();
        if text.is_empty() {
            continue;
        }
        markdown.push_str(&escape_markdown(text));
        markdown.push('\n');
        wrote_line = true;
    }
    if wrote_line {
        markdown.push('\n');
    }
}

/// Escape a source line so its literal punctuation cannot create Markdown
/// structure such as links, emphasis or headings.
fn escape_markdown(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    let digits = text.bytes().take_while(u8::is_ascii_digit).count();
    let ordered_marker = (1..=9).contains(&digits)
        && matches!(text.as_bytes().get(digits), Some(b'.' | b')'))
        && text
            .as_bytes()
            .get(digits + 1)
            .is_none_or(u8::is_ascii_whitespace);
    for (offset, character) in text.char_indices() {
        if matches!(
            character,
            '\\' | '`' | '*' | '_' | '[' | ']' | '<' | '>' | '&' | '|' | '~'
        ) || (offset == 0 && matches!(character, '#' | '-' | '+' | '='))
            || (ordered_marker && offset == digits)
        {
            escaped.push('\\');
        }
        escaped.push(character);
    }
    escaped
}

/// Encode an image as PNG, letting MuPDF convert colors the encoder cannot represent.
fn image_png(block: &TextBlock) -> Result<Vec<u8>> {
    let image = block.image().context("Image block has no image")?;
    let pixmap = if image
        .color_space()
        .is_some_and(|cs| !cs.is_rgb() && !cs.is_gray())
    {
        let width = i32::try_from(image.width()).context("Image width out of range")?;
        let height = i32::try_from(image.height()).context("Image height out of range")?;
        let mut pixmap = Pixmap::new_with_w_h(&Colorspace::device_rgb(), width, height, true)?;
        pixmap.clear()?;
        let transform = Matrix::new_scale(width as f32, height as f32);
        Device::from_pixmap(&pixmap)?.fill_image(
            &image,
            &transform,
            1.0,
            ColorParams::default(),
        )?;
        pixmap
    } else {
        image.to_pixmap().context("Failed to decode image block")?
    };
    let mut png = Vec::new();
    pixmap
        .write_to(&mut png, ImageFormat::PNG)
        .context("Failed to encode image as PNG")?;
    Ok(png)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text::SourceRange;

    const TEXT_PDF: &[u8] = include_bytes!("../../tests/fixtures/text.pdf");
    const BLANK_PDF: &[u8] = include_bytes!("../../tests/fixtures/blank.pdf");
    const RESOURCE_PDF: &[u8] = include_bytes!("../../tests/fixtures/resource.pdf");
    /// Type 3 font with custom `/Differences` glyph names: only the font's
    /// `/ToUnicode` CMap yields real text.
    const TYPE3_PDF: &[u8] = include_bytes!("../../tests/fixtures/type3.pdf");
    /// Minimal OOXML packages: `_rels/.rels` plus one document part each.
    const OFFICE_DOCX: &[u8] = include_bytes!("../../tests/fixtures/office.docx");
    const OFFICE_XLSX: &[u8] = include_bytes!("../../tests/fixtures/office.xlsx");
    const OFFICE_PPTX: &[u8] = include_bytes!("../../tests/fixtures/office.pptx");

    /// Extract `source` as the format with MIME type `mime`.
    fn extract(mime: &str, source: &[u8]) -> ParsedExtraction {
        let parser = MupdfParser;
        let format = parser
            .formats()
            .iter()
            .find(|format| format.mime == mime)
            .expect("supported MIME type");
        parser.extract(format, source).unwrap()
    }

    #[test]
    fn extract_digital_text_pdf() {
        let result = extract("application/pdf", TEXT_PDF).extraction;
        assert_eq!(result.page_count(), Some(1));
        assert_eq!(result.parser.name, "mupdf");
        assert!(result.resources.is_empty());

        let projection = result.project_text();
        assert!(projection
            .text()
            .contains("This is a test document with enough characters to count as digital"));
        assert_eq!(
            projection.source_range(0, projection.text().len()),
            Some(SourceRange { start: 1, end: 1 })
        );
    }

    #[test]
    fn extract_blank_pdf() {
        let result = extract("application/pdf", BLANK_PDF).extraction;
        assert_eq!(result.page_count(), Some(1));
        assert!(result.project_text().text().is_empty());
    }

    #[test]
    fn extract_type3_custom_encoding_pdf() {
        let result = extract("application/pdf", TYPE3_PDF).extraction;
        assert_eq!(result.project_text().text().trim(), "Search for evidence");
    }

    #[test]
    fn extract_pdf_image_as_resource_link() {
        let parsed = extract("application/pdf", RESOURCE_PDF);
        let extraction = parsed.extraction;
        assert_eq!(extraction.page_count(), Some(1));
        assert_eq!(parsed.resources.len(), 1);

        let resource = &parsed.resources[0];
        assert_eq!(resource.mime, "image/png");
        assert!(resource.bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
        let hash = Hash::new(&resource.bytes);
        assert_eq!(extraction.resources, BTreeSet::from([hash]));

        let link_at = extraction.markdown.find("![](blob:").unwrap();
        assert_eq!(
            extraction.resource_links(0, extraction.markdown.len()),
            vec![hash]
        );
        assert!(extraction.resource_links(0, link_at).is_empty());
        assert_eq!(
            extraction.source_range(link_at, extraction.markdown.len()),
            Some(SourceRange { start: 1, end: 1 })
        );
        let projection = extraction.project_text();
        assert!(projection.text().contains("Figure evidence follows."));
        assert!(projection
            .text()
            .contains("This is a test document with an image."));
        assert_eq!(projection.text().matches("image").count(), 1);
        assert!(!projection.text().contains("blob:"));
    }

    #[test]
    fn extract_html_document() {
        let source = br#"<html>
            <body>
                <h1>Quarterly review</h1>
                <p>Revenue grew across every region.</p>
            </body>
        </html>"#;
        let result = extract("text/html", source).extraction;
        let projection = result.project_text();
        assert!(
            projection.text().contains("Quarterly review"),
            "missing heading: {:?}",
            projection.text()
        );
        assert!(
            projection
                .text()
                .contains("Revenue grew across every region."),
            "missing paragraph: {:?}",
            projection.text()
        );
        assert!(result.page_count().unwrap() >= 1);
        assert_eq!(
            projection.source_range(0, projection.text().len()),
            Some(SourceRange { start: 1, end: 1 })
        );
    }

    #[test]
    fn extract_plain_text_document() {
        let source = b"first line of the note\nsecond line of the note\n";
        let result = extract("text/plain", source).extraction;
        let projection = result.project_text();
        assert!(
            projection.text().contains("first line of the note"),
            "missing first line: {:?}",
            projection.text()
        );
        assert!(
            projection.text().contains("second line of the note"),
            "missing second line: {:?}",
            projection.text()
        );
        assert!(result.page_count().unwrap() >= 1);
        assert_eq!(
            projection.source_range(0, projection.text().len()),
            Some(SourceRange { start: 1, end: 1 })
        );
    }

    #[test]
    fn extract_docx_document() {
        let result = extract(
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
            OFFICE_DOCX,
        )
        .extraction;
        let projection = result.project_text();
        assert!(
            projection
                .text()
                .contains("The quarterly report explains revenue growth."),
            "missing paragraph: {:?}",
            projection.text()
        );
        assert!(
            projection.text().contains("Second paragraph of the memo."),
            "missing second paragraph: {:?}",
            projection.text()
        );
        assert!(result.page_count().unwrap() >= 1);
    }

    #[test]
    fn extract_xlsx_document() {
        let result = extract(
            "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
            OFFICE_XLSX,
        )
        .extraction;
        let projection = result.project_text();
        for expected in ["Region", "Revenue", "North", "1250"] {
            assert!(
                projection.text().contains(expected),
                "missing {expected:?}: {:?}",
                projection.text()
            );
        }
        assert!(result.page_count().unwrap() >= 1);
    }

    #[test]
    fn extract_pptx_document() {
        let result = extract(
            "application/vnd.openxmlformats-officedocument.presentationml.presentation",
            OFFICE_PPTX,
        )
        .extraction;
        let projection = result.project_text();
        assert!(
            projection.text().contains("Findings from the field"),
            "missing title: {:?}",
            projection.text()
        );
        assert!(
            projection
                .text()
                .contains("Revenue grew across every region."),
            "missing body: {:?}",
            projection.text()
        );
        assert!(result.page_count().unwrap() >= 1);
    }
}
