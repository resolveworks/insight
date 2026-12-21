//! Identify evidence in the source Markdown before cutting bounded passages.

use std::ops::Range;

use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};

use super::{Citation, EvidenceSegment, Passage, ResearchError};

#[derive(Clone, Copy)]
enum Unit {
    Context,
    Block,
    Item,
}

struct Segment {
    range: Range<usize>,
    citable: bool,
    image: Option<String>,
}

/// One extraction and its identity, shared by every passage on a result page.
pub(crate) struct PassageSource<'a> {
    text: &'a str,
    parts: Vec<Segment>,
    file_name: &'a str,
    collection_id: &'a str,
    file_id: &'a str,
    revision: &'a str,
}

impl<'a> PassageSource<'a> {
    pub(crate) fn new(
        text: &'a str,
        file_name: &'a str,
        collection_id: &'a str,
        file_id: &'a str,
        revision: &'a str,
    ) -> Self {
        Self {
            text,
            parts: segments(text),
            file_name,
            collection_id,
            file_id,
            revision,
        }
    }

    pub(crate) fn window(
        &self,
        Range { start, end }: Range<usize>,
        highlight: Option<Range<usize>>,
    ) -> Result<Passage, ResearchError> {
        let text = self.text;
        if text.get(start..end).is_none() {
            return Err(ResearchError::InvalidRange {
                message: format!(
                    "bytes {start}..{end} are not a range of the {}-byte text",
                    text.len()
                ),
            });
        }

        let highlight = highlight.map(|range| {
            let highlight_start = range.start.clamp(start, end);
            let highlight_end = range.end.clamp(highlight_start, end);
            text.floor_char_boundary(highlight_start) - start
                ..text.ceil_char_boundary(highlight_end) - start
        });

        Ok(Passage {
            citation: Citation {
                collection_id: self.collection_id.to_owned(),
                file_id: self.file_id.to_owned(),
                file_name: self.file_name.to_owned(),
                revision: self.revision.to_owned(),
                start_byte: start,
                end_byte: end,
            },
            segments: self.slice(start..end),
            highlight,
            total_bytes: text.len(),
            has_more_before: start > 0,
            has_more_after: end < text.len(),
        })
    }

    /// Keep a figure's identity even when the window cuts through its Markdown.
    fn slice(&self, range: Range<usize>) -> Vec<EvidenceSegment> {
        if range.is_empty() {
            return Vec::new();
        }
        let first = self
            .parts
            .partition_point(|part| part.range.end <= range.start);
        self.parts[first..]
            .iter()
            .take_while(|part| part.range.start < range.end)
            .map(|part| {
                let start = part.range.start.max(range.start);
                let end = part.range.end.min(range.end);
                let text = &self.text[start..end];
                EvidenceSegment {
                    needs_handle: part.citable && (part.image.is_some() || !text.trim().is_empty()),
                    handle: None,
                    image: part.image.clone(),
                    text: text.to_owned(),
                }
            })
            .collect()
    }
}

fn segments(text: &str) -> Vec<Segment> {
    let mut parts = Vec::new();
    let mut cursor = 0;
    let mut units = vec![Unit::Context];
    for (event, range) in Parser::new_ext(text, Options::ENABLE_TABLES).into_offset_iter() {
        let current = *units.last().expect("root context");
        match event {
            Event::Start(Tag::Image { dest_url, .. }) if range.end > cursor => {
                let start = range.start.max(cursor);
                push(&mut parts, cursor..start, current);
                parts.push(Segment {
                    range: start..range.end,
                    citable: true,
                    image: Some(dest_url.into_string()),
                });
                cursor = range.end;
            }
            Event::Start(tag) => {
                let unit = match tag {
                    // Loose lists have paragraph events; tight ones don't.
                    // In either case use the list item as the addressable unit.
                    Tag::Paragraph if !matches!(current, Unit::Item) => Unit::Block,
                    Tag::Heading { .. } | Tag::CodeBlock(_) | Tag::TableHead | Tag::TableRow => {
                        Unit::Block
                    }
                    Tag::Item => Unit::Item,
                    Tag::BlockQuote(_) => Unit::Context,
                    _ => continue,
                };
                // Adjacent blocks can share source whitespace at a boundary.
                let start = range.start.max(cursor);
                push(&mut parts, cursor..start, current);
                cursor = start;
                units.push(unit);
            }
            Event::End(tag) => match tag {
                TagEnd::Paragraph if matches!(current, Unit::Item) => (),
                TagEnd::Paragraph
                | TagEnd::Heading(_)
                | TagEnd::CodeBlock
                | TagEnd::TableHead
                | TagEnd::TableRow
                | TagEnd::Item
                | TagEnd::BlockQuote(_) => {
                    let end = range.end.max(cursor);
                    push(&mut parts, cursor..end, current);
                    cursor = end;
                    units.pop();
                }
                _ => (),
            },
            _ => (),
        }
    }
    push(&mut parts, cursor..text.len(), Unit::Context);
    parts
}

fn push(parts: &mut Vec<Segment>, range: Range<usize>, unit: Unit) {
    if !range.is_empty() {
        parts.push(Segment {
            range,
            citable: !matches!(unit, Unit::Context),
            image: None,
        });
    }
}
