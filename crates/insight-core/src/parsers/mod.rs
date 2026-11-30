//! Parser backends and the registry that routes stored documents to them.
//!
//! This module is the seam an external plugin backend will plug into: a
//! parser declares the formats it accepts, and the registry owns the mapping
//! from a document's MIME type or file extension to exactly one parser.

mod mupdf;

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use anyhow::{bail, ensure, Context, Result};
use iroh_blobs::Hash;

use crate::text::{Extraction, ParserId, Unit};

pub use mupdf::MupdfParser;

/// A source blob produced by a parser and linked from its Markdown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractedSource {
    /// The source's bytes, stored as a blob.
    pub bytes: Vec<u8>,
    /// The source's MIME type.
    pub mime: &'static str,
}

/// What a parser returns: the extraction and the unique sources it links to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedExtraction {
    pub extraction: Extraction,
    pub sources: Vec<ExtractedSource>,
}

/// How one source occurrence appears in extraction Markdown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SourcePresentation {
    Link,
    Image,
}

/// Builds extraction Markdown and the unique sources it links to.
///
/// A source is registered by emitting its occurrence: the builder records the
/// bytes and hash, so a source emitted more than once under different labels is
/// stored once while every occurrence keeps its label and position. Markdown
/// added with [`Self::push_markdown`] never registers a source, even when it
/// happens to contain a `blob:` link.
pub struct ExtractionBuilder {
    parser: ParserId,
    markdown: String,
    sources: Vec<ExtractedSource>,
    source_indexes: BTreeMap<Hash, usize>,
}

impl ExtractionBuilder {
    /// Start an extraction attributed to `parser`.
    pub fn new(parser: ParserId) -> Self {
        Self {
            parser,
            markdown: String::new(),
            sources: Vec::new(),
            source_indexes: BTreeMap::new(),
        }
    }

    /// Append Markdown that does not itself link a source.
    pub fn push_markdown(&mut self, markdown: &str) {
        self.markdown.push_str(markdown);
    }

    /// The extraction Markdown's current byte length.
    pub fn markdown_len(&self) -> usize {
        self.markdown.len()
    }

    /// Append `label` as a plain link to `source`.
    pub fn link(&mut self, label: &str, source: ExtractedSource) -> Result<()> {
        self.append_source(SourcePresentation::Link, label, source)
    }

    /// Append `label` as an embedded image of `source`.
    pub fn image(&mut self, label: &str, source: ExtractedSource) -> Result<()> {
        self.append_source(SourcePresentation::Image, label, source)
    }

    /// Finish the extraction with its source units.
    pub fn finish(self, units: Vec<Unit>) -> ParsedExtraction {
        ParsedExtraction {
            extraction: Extraction {
                parser: self.parser,
                markdown: self.markdown,
                units,
                resources: self.source_indexes.keys().copied().collect(),
            },
            sources: self.sources,
        }
    }

    fn append_source(
        &mut self,
        presentation: SourcePresentation,
        label: &str,
        source: ExtractedSource,
    ) -> Result<()> {
        let hash = Hash::new(&source.bytes);
        match self.source_indexes.get(&hash) {
            Some(&index) => ensure!(
                self.sources[index].mime == source.mime,
                "source {hash} was emitted with MIME types '{}' and '{}'",
                self.sources[index].mime,
                source.mime
            ),
            None => {
                self.source_indexes.insert(hash, self.sources.len());
                self.sources.push(source);
            }
        }

        if !self.markdown.is_empty() && !self.markdown.ends_with("\n\n") {
            self.markdown.push('\n');
        }
        if presentation == SourcePresentation::Image {
            self.markdown.push('!');
        }
        self.markdown.push('[');
        push_link_label(&mut self.markdown, label);
        self.markdown.push_str("](blob:");
        self.markdown.push_str(&hash.to_string());
        self.markdown.push_str(")\n\n");
        Ok(())
    }
}

/// Write `label` as link text without letting it create Markdown structure.
fn push_link_label(markdown: &mut String, label: &str) {
    for character in label.chars() {
        if matches!(character, '\\' | '[' | ']') {
            markdown.push('\\');
        }
        markdown.push(character);
    }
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

    use crate::text::SourceLocation;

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

    struct LinkedSourceParser;

    impl Parser for LinkedSourceParser {
        fn id(&self) -> ParserId {
            ParserId {
                name: "linked-source".to_string(),
            }
        }

        fn formats(&self) -> &'static [Format] {
            &[Format {
                mime: "application/x-linked-source",
                extensions: &["linked-source"],
            }]
        }

        fn extract(&self, _format: &Format, _source: &[u8]) -> Result<ParsedExtraction> {
            let unregistered = Hash::new(b"unregistered source");
            let mut builder = ExtractionBuilder::new(self.id());
            builder.push_markdown(&format!(
                "Literal \\*markup\\* and \\[link\\], with ![fake](blob:{unregistered}).\n\n"
            ));
            builder.image(
                "Chart [draft]",
                ExtractedSource {
                    bytes: IMAGE_BYTES.to_vec(),
                    mime: "image/png",
                },
            )?;
            builder.link(
                "Attachment",
                ExtractedSource {
                    bytes: IMAGE_BYTES.to_vec(),
                    mime: "image/png",
                },
            )?;
            builder.link(
                "Other",
                ExtractedSource {
                    bytes: ATTACHMENT_BYTES.to_vec(),
                    mime: "text/plain",
                },
            )?;
            let markdown_len = builder.markdown_len();
            Ok(builder.finish(vec![Unit {
                location: SourceLocation::Page(1),
                spans: std::iter::once(0..markdown_len).collect(),
            }]))
        }
    }

    fn linked_source_extraction() -> ParsedExtraction {
        LinkedSourceParser
            .extract(&LinkedSourceParser.formats()[0], b"")
            .unwrap()
    }

    #[test]
    fn repeated_source_occurrences_keep_labels_and_store_one_payload() {
        let parsed = linked_source_extraction();
        let image_hash = Hash::new(IMAGE_BYTES);
        let attachment_hash = Hash::new(ATTACHMENT_BYTES);
        assert_eq!(parsed.sources.len(), 2);
        assert_eq!(parsed.sources[0].bytes, IMAGE_BYTES);
        assert_eq!(parsed.sources[0].mime, "image/png");
        assert_eq!(parsed.sources[1].bytes, ATTACHMENT_BYTES);
        assert_eq!(parsed.sources[1].mime, "text/plain");
        assert_eq!(
            parsed.extraction.resources,
            BTreeSet::from([image_hash, attachment_hash])
        );

        let image = format!(r"![Chart \[draft\]](blob:{image_hash})");
        let link = format!("[Attachment](blob:{image_hash})");
        let image_at = parsed.extraction.markdown.find(&image).unwrap();
        let link_at = parsed.extraction.markdown.find(&link).unwrap();
        assert!(
            image_at < link_at,
            "occurrences keep their emitted order: {:?}",
            parsed.extraction.markdown
        );
        assert_eq!(
            parsed
                .extraction
                .resource_links(image_at, image_at + image.len()),
            vec![image_hash]
        );
        assert_eq!(
            parsed
                .extraction
                .resource_links(link_at, link_at + link.len()),
            vec![image_hash]
        );
    }

    #[test]
    fn prose_links_are_not_registered_sources() {
        let extraction = linked_source_extraction().extraction;
        let unregistered = Hash::new(b"unregistered source");
        let fake = format!("![fake](blob:{unregistered})");
        let fake_at = extraction.markdown.find(&fake).unwrap();
        assert!(!extraction.resources.contains(&unregistered));
        assert!(extraction
            .resource_links(fake_at, fake_at + fake.len())
            .is_empty());
        assert!(
            extraction
                .markdown
                .contains(r"Literal \*markup\* and \[link\]"),
            "escaped prose survives unchanged: {}",
            extraction.markdown
        );
    }

    struct ConflictingSourceParser;

    impl Parser for ConflictingSourceParser {
        fn id(&self) -> ParserId {
            ParserId {
                name: "conflicting-source".to_string(),
            }
        }

        fn formats(&self) -> &'static [Format] {
            &[Format {
                mime: "application/x-conflicting-source",
                extensions: &["conflicting-source"],
            }]
        }

        fn extract(&self, _format: &Format, _source: &[u8]) -> Result<ParsedExtraction> {
            let mut builder = ExtractionBuilder::new(self.id());
            builder.link(
                "first",
                ExtractedSource {
                    bytes: b"same bytes".to_vec(),
                    mime: "image/png",
                },
            )?;
            builder.link(
                "second",
                ExtractedSource {
                    bytes: b"same bytes".to_vec(),
                    mime: "text/plain",
                },
            )?;
            Ok(builder.finish(Vec::new()))
        }
    }

    #[test]
    fn reusing_source_bytes_with_a_different_mime_type_is_an_error() {
        let error = ConflictingSourceParser
            .extract(&ConflictingSourceParser.formats()[0], b"")
            .unwrap_err();
        assert!(
            error.to_string().contains("image/png") && error.to_string().contains("text/plain"),
            "unexpected error: {error}"
        );
    }
}
