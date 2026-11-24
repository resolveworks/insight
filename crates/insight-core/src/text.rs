//! Extractions of a document's immutable source and their plain text
//! projection.

use std::ops::Range;

use serde::{Deserialize, Serialize};

/// Identifies the parser that produced an extraction.
///
/// `name` must not contain `/`; it is part of an iroh-docs key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParserId {
    pub name: String,
}

/// One piece of content extracted from a document's source.
///
/// The variants grow as parsers learn to extract more than text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExtractionItem {
    /// Extracted text.
    Text(String),
}

/// One page of a paginated source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Page {
    /// Content in source order. Empty when the page is blank.
    pub items: Vec<ExtractionItem>,
}

/// The content one parser extracted from a document's source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExtractionContent {
    /// Ordered pages; an item's page position implies its 1-based source page.
    /// An empty page keeps its place.
    Pages(Vec<Page>),
    /// Content without page structure.
    Unpaginated(Vec<ExtractionItem>),
}

/// What one parser extracted from a document's source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Extraction {
    /// The parser that produced this extraction.
    pub parser: ParserId,
    /// The extracted content.
    pub content: ExtractionContent,
}

impl Extraction {
    /// Number of pages in the source, when the content is paginated.
    pub fn page_count(&self) -> Option<usize> {
        match &self.content {
            ExtractionContent::Pages(pages) => Some(pages.len()),
            ExtractionContent::Unpaginated(_) => None,
        }
    }

    /// Project the extraction to plain text.
    pub fn project_text(&self) -> TextProjection {
        let mut text = String::new();
        let mut pages = Vec::new();
        match &self.content {
            ExtractionContent::Pages(content) => {
                for (index, page) in content.iter().enumerate() {
                    let start = text.len();
                    append_items(&mut text, &page.items);
                    if text.len() > start {
                        pages.push(ProjectedPage {
                            span: start..text.len(),
                            page: index + 1,
                        });
                    }
                }
            }
            ExtractionContent::Unpaginated(items) => append_items(&mut text, items),
        }
        TextProjection { text, pages }
    }
}

fn append_items(text: &mut String, items: &[ExtractionItem]) {
    for item in items {
        match item {
            ExtractionItem::Text(value) => text.push_str(value),
        }
    }
}

/// A byte range in an extraction's projected text and the page it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ProjectedPage {
    span: Range<usize>,
    page: usize,
}

/// Plain text projected from an extraction, with its page attribution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextProjection {
    text: String,
    /// Non-empty page spans in ascending byte order.
    pages: Vec<ProjectedPage>,
}

impl TextProjection {
    /// The projected text.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Consume the projection and return its text.
    pub fn into_text(self) -> String {
        self.text
    }

    /// Inclusive source page numbers covering the byte range `[start, end)`.
    ///
    /// Returns `None` when the range is empty or no page span overlaps it.
    pub fn source_range(&self, start_byte: usize, end_byte: usize) -> Option<SourceRange> {
        if end_byte <= start_byte {
            return None;
        }

        let first = self
            .pages
            .partition_point(|page| page.span.end <= start_byte);
        let mut range: Option<SourceRange> = None;
        for page in &self.pages[first..] {
            if page.span.start >= end_byte {
                break;
            }
            match &mut range {
                Some(range) => range.end = page.page,
                None => {
                    range = Some(SourceRange {
                        start: page.page,
                        end: page.page,
                    })
                }
            }
        }
        range
    }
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

    #[test]
    fn projects_page_text_and_locates_bytes_by_page() {
        let extraction = Extraction {
            parser: parser(),
            content: ExtractionContent::Pages(vec![
                Page {
                    items: vec![ExtractionItem::Text("one\n".to_string())],
                },
                Page { items: Vec::new() },
                Page {
                    items: vec![
                        ExtractionItem::Text("three".to_string()),
                        ExtractionItem::Text("\n".to_string()),
                    ],
                },
            ]),
        };

        assert_eq!(extraction.page_count(), Some(3));
        let projection = extraction.project_text();
        assert_eq!(projection.text(), "one\nthree\n");
        assert_eq!(
            projection.source_range(0, 4),
            Some(SourceRange { start: 1, end: 1 })
        );
        assert_eq!(
            projection.source_range(3, 5),
            Some(SourceRange { start: 1, end: 3 })
        );
        assert_eq!(
            projection.source_range(4, 10),
            Some(SourceRange { start: 3, end: 3 })
        );
        assert_eq!(projection.source_range(4, 4), None);
        assert_eq!(projection.source_range(10, 11), None);
        assert_eq!(projection.into_text(), "one\nthree\n");
    }

    #[test]
    fn keeps_blank_pages_in_the_page_count() {
        let extraction = Extraction {
            parser: parser(),
            content: ExtractionContent::Pages(vec![
                Page { items: Vec::new() },
                Page { items: Vec::new() },
            ]),
        };

        assert_eq!(extraction.page_count(), Some(2));
        assert_eq!(extraction.project_text().text(), "");
    }

    #[test]
    fn projects_unpaginated_content_without_page_attribution() {
        let extraction = Extraction {
            parser: parser(),
            content: ExtractionContent::Unpaginated(vec![
                ExtractionItem::Text("alpha".to_string()),
                ExtractionItem::Text("beta".to_string()),
            ]),
        };

        assert_eq!(extraction.page_count(), None);
        let projection = extraction.project_text();
        assert_eq!(projection.text(), "alphabeta");
        assert_eq!(projection.source_range(0, 10), None);
        assert_eq!(projection.into_text(), "alphabeta");
    }
}
