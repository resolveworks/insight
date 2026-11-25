//! Extractions of a document's immutable source: Markdown with links to
//! resource blobs, plus the source units those bytes came from.

use std::{
    collections::{BTreeSet, HashSet},
    ops::Range,
    str::FromStr,
};

use iroh_blobs::Hash;
use pulldown_cmark::{Event, Options, Parser as MarkdownParser, Tag, TagEnd};
use serde::{Deserialize, Serialize};

/// Options for reading extraction Markdown.
///
/// Extractions are plain CommonMark written by parsers; the GFM extensions
/// are enabled so a source Markdown file keeps the tables, task lists and
/// strike-through a reader expects.
const MARKDOWN_OPTIONS: Options = Options::ENABLE_TABLES
    .union(Options::ENABLE_STRIKETHROUGH)
    .union(Options::ENABLE_TASKLISTS);

/// Identifies the parser that produced an extraction.
///
/// `name` must not contain `/`; it is part of an iroh-docs key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParserId {
    pub name: String,
}

/// Where a piece of an extraction's Markdown came from in the source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceLocation {
    /// A 1-based page of a paginated source.
    Page(usize),
}

/// One addressable unit of a source, with the Markdown bytes it produced.
///
/// A unit stays in the list even when it produced no text, so blank pages
/// still count. Spans are byte ranges into the exact Markdown revision the
/// unit belongs to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unit {
    pub location: SourceLocation,
    pub spans: Vec<Range<usize>>,
}

/// What one parser extracted from a document's source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Extraction {
    /// The parser that produced this extraction.
    pub parser: ParserId,
    /// The extracted content as Markdown.
    pub markdown: String,
    /// Source locations mapped onto `markdown`.
    pub units: Vec<Unit>,
    /// Resource blobs linked from `markdown`.
    pub resources: BTreeSet<Hash>,
}

impl Extraction {
    /// Number of pages in the source, when its units are pages.
    pub fn page_count(&self) -> Option<usize> {
        let mut count = None;
        for unit in &self.units {
            let SourceLocation::Page(page) = unit.location;
            count = Some(count.map_or(page, |current: usize| current.max(page)));
        }
        count
    }

    /// Project the extraction to its visible plain text.
    pub fn project_text(&self) -> TextProjection {
        TextProjection::new(&self.markdown, &self.units)
    }

    /// Inclusive source pages covering the Markdown byte range `[start, end)`.
    ///
    /// Returns `None` when the range is empty or no unit span overlaps it.
    pub fn source_range(&self, start_byte: usize, end_byte: usize) -> Option<SourceRange> {
        if end_byte <= start_byte {
            return None;
        }
        unit_source_range(&self.units, start_byte..end_byte)
    }

    /// Registered resources with a Markdown link overlapping `[start, end)`.
    /// Results are distinct and ordered by first occurrence.
    pub fn resource_links(&self, start_byte: usize, end_byte: usize) -> Vec<Hash> {
        if self.resources.is_empty() || end_byte <= start_byte {
            return Vec::new();
        }
        let mut links = Vec::new();
        let mut seen = HashSet::new();
        for (event, range) in
            MarkdownParser::new_ext(&self.markdown, MARKDOWN_OPTIONS).into_offset_iter()
        {
            let destination = match event {
                Event::Start(Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. }) => dest_url,
                _ => continue,
            };
            if range.end <= start_byte || range.start >= end_byte {
                continue;
            }
            let Some(hash) = resource_hash(&destination) else {
                continue;
            };
            if self.resources.contains(&hash) && seen.insert(hash) {
                links.push(hash);
            }
        }
        links
    }
}

/// Parse a `blob:{hash}` Markdown destination.
fn resource_hash(destination: &str) -> Option<Hash> {
    Hash::from_str(destination.strip_prefix("blob:")?).ok()
}

/// Inclusive first and last source pages overlapping a Markdown byte range.
fn unit_source_range(units: &[Unit], markdown: Range<usize>) -> Option<SourceRange> {
    let mut range: Option<SourceRange> = None;
    for unit in units {
        let SourceLocation::Page(page) = unit.location;
        if !unit
            .spans
            .iter()
            .any(|span| span.start < markdown.end && span.end > markdown.start)
        {
            continue;
        }
        match &mut range {
            Some(range) => {
                range.start = range.start.min(page);
                range.end = range.end.max(page);
            }
            None => {
                range = Some(SourceRange {
                    start: page,
                    end: page,
                })
            }
        }
    }
    range
}

/// One run of projected text and the Markdown bytes it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ProjectedSegment {
    text: Range<usize>,
    markdown: Range<usize>,
    mapping: OffsetMapping,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum OffsetMapping {
    Direct,
    Escaped(Vec<usize>),
    WholeEvent,
}

impl ProjectedSegment {
    fn markdown_span(&self, start: usize, end: usize) -> Range<usize> {
        let base = self.markdown.start;
        match &self.mapping {
            OffsetMapping::Direct => base + start..base + end,
            OffsetMapping::Escaped(offsets) => base + offsets[start]..base + offsets[end],
            OffsetMapping::WholeEvent => self.markdown.clone(),
        }
    }
}

/// Plain text projected from an extraction, with its Markdown mapping.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextProjection {
    text: String,
    segments: Vec<ProjectedSegment>,
    units: Vec<Unit>,
}

impl TextProjection {
    fn new(markdown: &str, units: &[Unit]) -> Self {
        let mut text = String::new();
        let mut segments = Vec::new();
        let mut pending_break = None;
        for (event, range) in MarkdownParser::new_ext(markdown, MARKDOWN_OPTIONS).into_offset_iter()
        {
            match event {
                Event::Text(value)
                | Event::Code(value)
                | Event::InlineMath(value)
                | Event::DisplayMath(value) => {
                    flush_break(&mut text, &mut segments, markdown, &mut pending_break);
                    push_markdown_segment(&mut text, &mut segments, markdown, range, &value);
                }
                Event::SoftBreak | Event::HardBreak => {
                    pending_break = None;
                    let range = trailing_character(markdown, range);
                    push_markdown_segment(&mut text, &mut segments, markdown, range, "\n");
                }
                Event::Rule => {
                    flush_break(&mut text, &mut segments, markdown, &mut pending_break);
                    let range = trailing_character(markdown, range);
                    push_markdown_segment(&mut text, &mut segments, markdown, range, "\n");
                }
                Event::End(
                    TagEnd::Paragraph
                    | TagEnd::Heading(_)
                    | TagEnd::Item
                    | TagEnd::CodeBlock
                    | TagEnd::FootnoteDefinition
                    | TagEnd::DefinitionListDefinition
                    | TagEnd::DefinitionListTitle,
                ) => {
                    if !text.ends_with('\n') {
                        pending_break = Some(trailing_character(markdown, range));
                    }
                }
                Event::End(TagEnd::TableCell) => {
                    flush_break(&mut text, &mut segments, markdown, &mut pending_break);
                    if !text.ends_with(['\n', '\t']) {
                        let range = trailing_character(markdown, range);
                        push_markdown_segment(&mut text, &mut segments, markdown, range, "\t");
                    }
                }
                Event::End(TagEnd::TableRow) if !text.ends_with('\n') => {
                    pending_break = Some(trailing_character(markdown, range));
                }
                _ => {}
            }
        }
        Self {
            text,
            segments,
            units: units.to_vec(),
        }
    }

    /// The projected text.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Consume the projection and return its text.
    pub fn into_text(self) -> String {
        self.text
    }

    /// Inclusive source page numbers covering the visible-text byte range
    /// `[start, end)`.
    ///
    /// Returns `None` when the range is empty or no page span overlaps it.
    pub fn source_range(&self, start_byte: usize, end_byte: usize) -> Option<SourceRange> {
        let markdown = self.markdown_range(start_byte, end_byte)?;
        unit_source_range(&self.units, markdown)
    }

    /// The Markdown byte range that produced the visible-text byte range
    /// `[start, end)`.
    ///
    /// Returns `None` when the range is empty or outside the projection.
    pub fn markdown_range(&self, start_byte: usize, end_byte: usize) -> Option<Range<usize>> {
        if end_byte <= start_byte || end_byte > self.text.len() {
            return None;
        }
        let mut range: Option<Range<usize>> = None;
        let first = self
            .segments
            .partition_point(|segment| segment.text.end <= start_byte);
        for segment in &self.segments[first..] {
            if segment.text.start >= end_byte {
                break;
            }
            let start = start_byte.saturating_sub(segment.text.start);
            let end = end_byte
                .saturating_sub(segment.text.start)
                .min(segment.text.len());
            let segment_range = segment.markdown_span(start, end);
            match &mut range {
                Some(range) => {
                    range.start = range.start.min(segment_range.start);
                    range.end = range.end.max(segment_range.end);
                }
                None => range = Some(segment_range),
            }
        }
        range.filter(|range| range.start < range.end)
    }
}

/// Emit a pending block separator before the next visible text.
fn flush_break(
    text: &mut String,
    segments: &mut Vec<ProjectedSegment>,
    markdown: &str,
    pending_break: &mut Option<Range<usize>>,
) {
    if let Some(range) = pending_break.take() {
        if !text.ends_with('\n') {
            push_markdown_segment(text, segments, markdown, range, "\n");
        }
    }
}

fn trailing_character(markdown: &str, range: Range<usize>) -> Range<usize> {
    let start = markdown[range.clone()]
        .char_indices()
        .next_back()
        .map_or(range.end, |(offset, _)| range.start + offset);
    start..range.end
}

fn push_markdown_segment(
    text: &mut String,
    segments: &mut Vec<ProjectedSegment>,
    markdown: &str,
    mut source: Range<usize>,
    value: &str,
) {
    if value.is_empty() {
        return;
    }
    // Pulldown reports an escaped character's range without its backslash.
    // Include the escape so a Markdown read returns the same literal text.
    if source.start > 0
        && markdown.as_bytes()[source.start - 1] == b'\\'
        && markdown[source.start..]
            .chars()
            .next()
            .is_some_and(|character| character.is_ascii_punctuation())
    {
        source.start -= 1;
    }
    let start = text.len();
    text.push_str(value);
    let raw = &markdown[source.clone()];
    let mapping = if raw == value {
        OffsetMapping::Direct
    } else if let Some(offsets) = source_offsets(raw, value) {
        OffsetMapping::Escaped(offsets)
    } else {
        // Entities and synthetic separators need not have a one-to-one offset.
        OffsetMapping::WholeEvent
    };
    segments.push(ProjectedSegment {
        text: start..text.len(),
        markdown: source,
        mapping,
    });
}

/// Map visible-text byte boundaries to offsets in the Markdown source that
/// produced them, accounting for backslash escapes.
fn source_offsets(source: &str, visible: &str) -> Option<Vec<usize>> {
    let mut offsets = vec![0; visible.len() + 1];
    let mut source_at = 0;
    let mut visible_at = 0;
    while visible_at < visible.len() {
        if source[source_at..].starts_with('\\') {
            let escaped = source[source_at + 1..].chars().next()?;
            if escaped.is_ascii_punctuation() && visible[visible_at..].starts_with(escaped) {
                let length = escaped.len_utf8();
                offsets[visible_at] = source_at;
                for offset in 1..=length {
                    offsets[visible_at + offset] = source_at + 1 + offset;
                }
                source_at += 1 + length;
                visible_at += length;
                continue;
            }
        }
        let character = source[source_at..].chars().next()?;
        if !visible[visible_at..].starts_with(character) {
            return None;
        }
        let length = character.len_utf8();
        for offset in 0..length {
            offsets[visible_at + offset] = source_at + offset;
        }
        offsets[visible_at + length] = source_at + length;
        source_at += length;
        visible_at += length;
    }
    offsets[visible.len()] = source.len();
    Some(offsets)
}

/// Convert a zero-based character offset to a UTF-8 byte offset.
///
/// Returns `Some(text.len())` for an offset equal to the character count.
pub(crate) fn char_to_byte(text: &str, char_offset: usize) -> Option<usize> {
    if char_offset == 0 {
        return Some(0);
    }
    if let Some((byte, _)) = text.char_indices().nth(char_offset) {
        return Some(byte);
    }
    (char_offset == text.chars().count()).then_some(text.len())
}

/// An inclusive range of source unit numbers (pages) in an extraction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SourceRange {
    /// First source unit number.
    pub start: usize,
    /// Last source unit number.
    pub end: usize,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parser() -> ParserId {
        ParserId {
            name: "test".to_string(),
        }
    }

    fn extraction(markdown: &str, units: Vec<Unit>, resources: BTreeSet<Hash>) -> Extraction {
        Extraction {
            parser: parser(),
            markdown: markdown.to_string(),
            units,
            resources,
        }
    }

    #[test]
    fn projects_visible_markdown_and_locates_bytes_by_page() {
        let extraction = extraction(
            "one\n\nthree **bold** and [four](https://example.com)\n",
            vec![
                Unit {
                    location: SourceLocation::Page(1),
                    spans: std::iter::once(0..4).collect(),
                },
                Unit {
                    location: SourceLocation::Page(2),
                    spans: Vec::new(),
                },
                Unit {
                    location: SourceLocation::Page(3),
                    spans: std::iter::once(4..extraction_len()).collect(),
                },
            ],
            BTreeSet::new(),
        );

        assert_eq!(extraction.page_count(), Some(3));
        let projection = extraction.project_text();
        assert_eq!(
            projection.text(),
            "one\nthree bold and four",
            "Markdown syntax and link destinations are not visible text"
        );
        assert_eq!(
            projection.source_range(0, 4),
            Some(SourceRange { start: 1, end: 1 })
        );
        assert_eq!(
            projection.source_range(3, 9),
            Some(SourceRange { start: 1, end: 3 })
        );
        assert_eq!(
            projection.source_range(4, 20),
            Some(SourceRange { start: 3, end: 3 })
        );
        assert_eq!(projection.source_range(4, 4), None);
        assert_eq!(projection.source_range(50, 51), None);
        assert_eq!(projection.into_text(), "one\nthree bold and four");
    }

    fn extraction_len() -> usize {
        "one\n\nthree **bold** and [four](https://example.com)\n".len()
    }

    #[test]
    fn maps_visible_text_back_to_exact_markdown_offsets() {
        let markdown = "one\n\nthree **bold** and [four](https://example.com)\n";
        let extraction = extraction(markdown, Vec::new(), BTreeSet::new());
        let projection = extraction.project_text();

        let first = projection.text().find("one").unwrap();
        assert_eq!(projection.markdown_range(first, first + 3), Some(0..3));
        let bold = projection.text().find("bold").unwrap();
        assert_eq!(
            projection.markdown_range(bold, bold + 4),
            Some(markdown.find("bold").unwrap()..markdown.find("bold").unwrap() + 4)
        );
        let four = projection.text().find("four").unwrap();
        assert_eq!(
            projection.markdown_range(four, four + 4),
            Some(markdown.find("four").unwrap()..markdown.find("four").unwrap() + 4)
        );
    }

    #[test]
    fn maps_escaped_text_back_to_markdown() {
        let markdown = r"literal \*markup\* and \[link\]";
        let extraction = extraction(markdown, Vec::new(), BTreeSet::new());
        let projection = extraction.project_text();
        assert_eq!(projection.text(), "literal *markup* and [link]");
        let start = projection.text().find("*markup*").unwrap();
        assert_eq!(
            projection.markdown_range(start, start + "*markup*".len()),
            Some(
                markdown.find(r"\*markup\*").unwrap()
                    ..markdown.find(r"\*markup\*").unwrap() + r"\*markup\*".len()
            )
        );
    }

    #[test]
    fn keeps_blank_pages_in_the_page_count() {
        let extraction = extraction(
            "",
            vec![
                Unit {
                    location: SourceLocation::Page(1),
                    spans: Vec::new(),
                },
                Unit {
                    location: SourceLocation::Page(2),
                    spans: Vec::new(),
                },
            ],
            BTreeSet::new(),
        );

        assert_eq!(extraction.page_count(), Some(2));
        assert_eq!(extraction.project_text().text(), "");
    }

    #[test]
    fn projects_unpaginated_content_without_page_attribution() {
        let extraction = extraction("alphabeta", Vec::new(), BTreeSet::new());

        assert_eq!(extraction.page_count(), None);
        let projection = extraction.project_text();
        assert_eq!(projection.text(), "alphabeta");
        assert_eq!(projection.source_range(0, 10), None);
        assert_eq!(projection.into_text(), "alphabeta");
    }

    #[test]
    fn reports_registered_resource_links_overlapping_the_range() {
        let first = Hash::new(b"first resource");
        let second = Hash::new(b"second resource");
        let unregistered = Hash::new(b"not registered");
        let markdown = format!(
            "![chart](blob:{first}) and [sheet](blob:{second}).\n\
             ![unknown](blob:{unregistered})\n"
        );
        let resources = BTreeSet::from([first, second]);
        let extraction = extraction(&markdown, Vec::new(), resources);

        assert_eq!(
            extraction.resource_links(0, markdown.len()),
            vec![first, second],
            "links keep occurrence order and omit unregistered destinations"
        );
        assert_eq!(
            extraction.resource_links(0, "![chart".len()),
            vec![first],
            "a link remains followable when a bounded read cuts through it"
        );
        assert!(extraction
            .resource_links(markdown.find(" and").unwrap(), markdown.len())
            .contains(&second));
        assert!(extraction.resource_links(0, 0).is_empty());
    }
}
