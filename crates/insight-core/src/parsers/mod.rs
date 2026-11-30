//! Parser backends and the registry that routes stored documents to them.
//!
//! This module is the seam an external plugin backend will plug into: a
//! parser declares the formats it accepts, and the registry owns the mapping
//! from a document's MIME type or file extension to exactly one parser.

mod mupdf;

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use anyhow::{bail, ensure, Context, Result};
use iroh_blobs::Hash;

use crate::extraction::{Extraction, ParserId, Unit};

pub use mupdf::MupdfParser;

/// A linked source blob produced by a parser.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractedSource {
    /// The linked source's bytes, stored as a blob.
    pub bytes: Vec<u8>,
    /// The linked source's MIME type.
    pub mime: &'static str,
}

/// What a parser returns: the extraction and the unique linked sources it
/// emitted.
///
/// The fields stay private so a parser can only produce this through
/// [`ExtractionBuilder`], keeping the extraction's links and the linked-source
/// payloads consistent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedExtraction {
    extraction: Extraction,
    sources: Vec<ExtractedSource>,
}

impl ParsedExtraction {
    /// Split into the extraction and the unique linked-source payloads.
    pub fn into_parts(self) -> (Extraction, Vec<ExtractedSource>) {
        (self.extraction, self.sources)
    }
}

/// How one linked source occurrence appears in extraction Markdown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SourcePresentation {
    Link,
    Image,
}

/// Builds extraction Markdown and the unique linked sources it references.
///
/// A linked source is registered by emitting its occurrence: the builder
/// records the bytes and hash, so a linked source emitted more than once under
/// different labels is stored once while every occurrence keeps its label and
/// position. Markdown added with [`Self::push_markdown`] never registers a
/// linked source, even when it happens to contain a `blob:` link.
pub struct ExtractionBuilder {
    parser: ParserId,
    markdown: String,
    sources: BTreeMap<Hash, ExtractedSource>,
}

impl ExtractionBuilder {
    /// Start an extraction attributed to `parser`.
    pub fn new(parser: ParserId) -> Self {
        Self {
            parser,
            markdown: String::new(),
            sources: BTreeMap::new(),
        }
    }

    /// Append Markdown without a linked source.
    pub fn push_markdown(&mut self, markdown: &str) {
        self.markdown.push_str(markdown);
    }

    /// The extraction Markdown's current byte length.
    pub fn markdown_len(&self) -> usize {
        self.markdown.len()
    }

    /// Append `label` as a plain link to the linked source.
    pub fn link(&mut self, label: &str, source: ExtractedSource) -> Result<()> {
        self.append_source(SourcePresentation::Link, label, source)
    }

    /// Append `label` as an embedded image of the linked source.
    pub fn image(&mut self, label: &str, source: ExtractedSource) -> Result<()> {
        self.append_source(SourcePresentation::Image, label, source)
    }

    /// Finish the extraction with its source units.
    pub fn finish(self, units: Vec<Unit>) -> ParsedExtraction {
        let links = self.sources.keys().copied().collect();
        ParsedExtraction {
            extraction: Extraction {
                parser: self.parser,
                markdown: self.markdown,
                units,
                links,
            },
            sources: self.sources.into_values().collect(),
        }
    }

    fn append_source(
        &mut self,
        presentation: SourcePresentation,
        label: &str,
        source: ExtractedSource,
    ) -> Result<()> {
        let hash = Hash::new(&source.bytes);
        match self.sources.entry(hash) {
            Entry::Occupied(entry) => ensure!(
                entry.get().mime == source.mime,
                "source {hash} was emitted with MIME types '{}' and '{}'",
                entry.get().mime,
                source.mime
            ),
            Entry::Vacant(entry) => {
                entry.insert(source);
            }
        }

        if !self.markdown.is_empty() && !self.markdown.ends_with("\n\n") {
            self.markdown.push('\n');
        }
        if presentation == SourcePresentation::Image {
            self.markdown.push('!');
        }
        self.markdown.push('[');
        self.markdown.push_str(&escape_markdown(label));
        self.markdown.push_str("](blob:");
        self.markdown.push_str(&hash.to_string());
        self.markdown.push_str(")\n\n");
        Ok(())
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

/// One input format a parser accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Format {
    /// The format's MIME type, as stored on a document's metadata.
    pub mime: &'static str,
    /// File extensions (without the dot) that name this format.
    pub extensions: &'static [&'static str],
}

/// A backend that extracts text from one or more input formats.
pub trait Parser: Send + Sync {
    /// The identity recorded on the parser's extractions.
    fn id(&self) -> ParserId;

    /// The formats this parser accepts.
    fn formats(&self) -> &'static [Format];

    /// Extract text from a source in `format`.
    ///
    /// `format` is always one of [`Self::formats`].
    fn extract(&self, format: &Format, source: &[u8]) -> Result<ParsedExtraction>;
}

/// The set of parsers available to extraction.
///
/// Construction rejects overlapping claims so a MIME type or extension names
/// at most one parser.
pub struct Registry {
    parsers: Vec<Box<dyn Parser>>,
}

impl Registry {
    /// Build a registry from `parsers`.
    ///
    /// Fails when two parsers claim the same MIME type or the same extension.
    pub fn new(parsers: Vec<Box<dyn Parser>>) -> Result<Self> {
        let mut mimes: HashSet<&'static str> = HashSet::new();
        let mut extensions: HashSet<String> = HashSet::new();
        for parser in &parsers {
            for format in parser.formats() {
                if !mimes.insert(format.mime) {
                    bail!(
                        "MIME type '{}' is claimed by more than one parser",
                        format.mime
                    );
                }
                for extension in format.extensions {
                    if !extensions.insert(extension.to_ascii_lowercase()) {
                        bail!("extension '{extension}' is claimed by more than one parser");
                    }
                }
            }
        }
        Ok(Self { parsers })
    }

    /// The parser and format that handle `mime`.
    ///
    /// Fails when no parser accepts the MIME type.
    pub fn parser_for(&self, mime: &str) -> Result<(&dyn Parser, &'static Format)> {
        for parser in &self.parsers {
            for format in parser.formats() {
                if format.mime == mime {
                    return Ok((parser.as_ref(), format));
                }
            }
        }
        bail!("no parser handles MIME type '{mime}'")
    }

    /// The format named by `path`'s extension, matched case-insensitively.
    ///
    /// Fails when the path has no extension or no parser accepts it.
    pub fn format_for_path(&self, path: &Path) -> Result<&'static Format> {
        let extension = path
            .extension()
            .and_then(|extension| extension.to_str())
            .with_context(|| format!("{} has no file extension", path.display()))?;
        for parser in &self.parsers {
            for format in parser.formats() {
                if format
                    .extensions
                    .iter()
                    .any(|candidate| candidate.eq_ignore_ascii_case(extension))
                {
                    return Ok(format);
                }
            }
        }
        bail!("no parser handles the extension of {}", path.display())
    }
}

/// The registry of parsers this build ships with.
pub fn default_registry() -> Registry {
    Registry::new(vec![Box::new(MupdfParser)])
        .expect("the built-in parser registry has unique format claims")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    use crate::extraction::SourceLocation;

    struct StubParser;

    impl Parser for StubParser {
        fn id(&self) -> ParserId {
            ParserId {
                name: "stub".to_string(),
            }
        }

        fn formats(&self) -> &'static [Format] {
            &[Format {
                mime: "application/x-stub",
                extensions: &["stub"],
            }]
        }

        fn extract(&self, _format: &Format, _source: &[u8]) -> Result<ParsedExtraction> {
            Ok(ExtractionBuilder::new(self.id()).finish(Vec::new()))
        }
    }

    struct DuplicateMimeParser;

    impl Parser for DuplicateMimeParser {
        fn id(&self) -> ParserId {
            ParserId {
                name: "duplicate-mime".to_string(),
            }
        }

        fn formats(&self) -> &'static [Format] {
            &[Format {
                mime: "application/x-stub",
                extensions: &["other"],
            }]
        }

        fn extract(&self, _format: &Format, _source: &[u8]) -> Result<ParsedExtraction> {
            unreachable!("duplicate claims cannot be registered")
        }
    }

    struct DuplicateExtensionParser;

    impl Parser for DuplicateExtensionParser {
        fn id(&self) -> ParserId {
            ParserId {
                name: "duplicate-extension".to_string(),
            }
        }

        fn formats(&self) -> &'static [Format] {
            &[Format {
                mime: "application/x-duplicate-extension",
                extensions: &["stub"],
            }]
        }

        fn extract(&self, _format: &Format, _source: &[u8]) -> Result<ParsedExtraction> {
            unreachable!("duplicate claims cannot be registered")
        }
    }

    #[test]
    fn rejects_duplicate_mime_claims() {
        let error = Registry::new(vec![Box::new(StubParser), Box::new(DuplicateMimeParser)])
            .err()
            .expect("duplicate MIME claims must be rejected");
        assert!(
            error.to_string().contains("application/x-stub"),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn rejects_duplicate_extension_claims() {
        let error = Registry::new(vec![
            Box::new(StubParser),
            Box::new(DuplicateExtensionParser),
        ])
        .err()
        .expect("duplicate extension claims must be rejected");
        assert!(
            error.to_string().contains("stub"),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn every_supported_extension_maps_to_its_mime_type() {
        let registry = default_registry();
        let expected = [
            ("pdf", "application/pdf"),
            (
                "docx",
                "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
            ),
            (
                "xlsx",
                "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
            ),
            (
                "pptx",
                "application/vnd.openxmlformats-officedocument.presentationml.presentation",
            ),
            ("epub", "application/epub+zip"),
            ("html", "text/html"),
            ("htm", "text/html"),
            ("xhtml", "text/html"),
            ("txt", "text/plain"),
            ("md", "text/plain"),
            ("rst", "text/plain"),
        ];
        for (extension, mime) in expected {
            let path = std::path::Path::new("document").with_extension(extension);
            assert_eq!(
                registry.format_for_path(&path).unwrap().mime,
                mime,
                "extension {extension}"
            );
        }
        assert_eq!(
            registry
                .format_for_path(std::path::Path::new("REPORT.PDF"))
                .unwrap()
                .mime,
            "application/pdf",
            "extensions are matched case-insensitively"
        );
    }

    #[test]
    fn unknown_extension_is_an_error_naming_the_path() {
        let error = default_registry()
            .format_for_path(std::path::Path::new("/tmp/report.xyz"))
            .unwrap_err();
        assert!(
            error.to_string().contains("/tmp/report.xyz"),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn unknown_mime_type_is_an_error() {
        let error = default_registry()
            .parser_for("application/x-unknown")
            .err()
            .expect("unknown MIME types must be rejected");
        assert!(
            error.to_string().contains("application/x-unknown"),
            "unexpected error: {error}"
        );
    }

    const IMAGE_BYTES: &[u8] = b"original image bytes";
    const ATTACHMENT_BYTES: &[u8] = b"attachment bytes";

    fn test_parser() -> ParserId {
        ParserId {
            name: "test".to_string(),
        }
    }

    fn linked_sources() -> (Extraction, Vec<ExtractedSource>) {
        let unregistered = Hash::new(b"unregistered source");
        let mut builder = ExtractionBuilder::new(test_parser());
        builder.push_markdown(&format!(
            "Literal \\*markup\\* and \\[link\\], with ![fake](blob:{unregistered}).\n\n"
        ));
        builder
            .image(
                "Chart *[draft]*",
                ExtractedSource {
                    bytes: IMAGE_BYTES.to_vec(),
                    mime: "image/png",
                },
            )
            .unwrap();
        builder
            .link(
                "Attachment",
                ExtractedSource {
                    bytes: IMAGE_BYTES.to_vec(),
                    mime: "image/png",
                },
            )
            .unwrap();
        builder
            .link(
                "Other",
                ExtractedSource {
                    bytes: ATTACHMENT_BYTES.to_vec(),
                    mime: "text/plain",
                },
            )
            .unwrap();
        let markdown_len = builder.markdown_len();
        builder
            .finish(vec![Unit {
                location: SourceLocation::Page(1),
                spans: std::iter::once(0..markdown_len).collect(),
            }])
            .into_parts()
    }

    #[test]
    fn repeated_source_occurrences_keep_labels_and_store_one_payload() {
        let (extraction, sources) = linked_sources();
        let image_hash = Hash::new(IMAGE_BYTES);
        let attachment_hash = Hash::new(ATTACHMENT_BYTES);
        assert_eq!(sources.len(), 2);
        assert!(sources
            .iter()
            .any(|source| source.bytes == IMAGE_BYTES && source.mime == "image/png"));
        assert!(sources
            .iter()
            .any(|source| source.bytes == ATTACHMENT_BYTES && source.mime == "text/plain"));
        assert_eq!(
            extraction.links,
            BTreeSet::from([image_hash, attachment_hash])
        );

        let image = format!(r"![Chart \*\[draft\]\*](blob:{image_hash})");
        let link = format!("[Attachment](blob:{image_hash})");
        let image_at = extraction.markdown.find(&image).unwrap();
        let link_at = extraction.markdown.find(&link).unwrap();
        assert!(
            image_at < link_at,
            "occurrences keep their emitted order: {:?}",
            extraction.markdown
        );
        assert_eq!(
            extraction.links_in(image_at, image_at + image.len()),
            vec![image_hash]
        );
        assert_eq!(
            extraction.links_in(link_at, link_at + link.len()),
            vec![image_hash]
        );
    }

    #[test]
    fn prose_links_are_not_registered_sources() {
        let (extraction, _) = linked_sources();
        let unregistered = Hash::new(b"unregistered source");
        let fake = format!("![fake](blob:{unregistered})");
        let fake_at = extraction.markdown.find(&fake).unwrap();
        assert!(!extraction.links.contains(&unregistered));
        assert!(extraction
            .links_in(fake_at, fake_at + fake.len())
            .is_empty());
        assert!(
            extraction
                .markdown
                .contains(r"Literal \*markup\* and \[link\]"),
            "escaped prose survives unchanged: {}",
            extraction.markdown
        );
    }

    #[test]
    fn labels_keep_their_literal_markdown() {
        let mut builder = ExtractionBuilder::new(test_parser());
        builder
            .link(
                "Report *[draft]*",
                ExtractedSource {
                    bytes: b"label bytes".to_vec(),
                    mime: "text/plain",
                },
            )
            .unwrap();
        let (extraction, _) = builder.finish(Vec::new()).into_parts();
        let hash = Hash::new(b"label bytes");
        assert!(
            extraction
                .markdown
                .contains(&format!(r"[Report \*\[draft\]\*](blob:{hash})")),
            "label is escaped in Markdown: {}",
            extraction.markdown
        );
        assert_eq!(
            extraction.project_text().text().trim(),
            "Report *[draft]*",
            "label renders literally"
        );
    }

    #[test]
    fn reusing_source_bytes_with_a_different_mime_type_is_an_error() {
        let mut builder = ExtractionBuilder::new(test_parser());
        builder
            .link(
                "first",
                ExtractedSource {
                    bytes: b"same bytes".to_vec(),
                    mime: "image/png",
                },
            )
            .unwrap();
        let error = builder
            .link(
                "second",
                ExtractedSource {
                    bytes: b"same bytes".to_vec(),
                    mime: "text/plain",
                },
            )
            .unwrap_err();
        assert!(
            error.to_string().contains("image/png") && error.to_string().contains("text/plain"),
            "unexpected error: {error}"
        );
    }
}
