//! Split a bounded Markdown passage without altering its source bytes.

use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};
use unicode_segmentation::UnicodeSegmentation;

#[derive(Clone, Copy)]
enum Unit {
    Context,
    Sentences,
    Block,
    Item,
}

pub(super) struct Segment<'a> {
    pub text: &'a str,
    pub citable: bool,
    pub image: Option<String>,
}

/// The slices partition the original Markdown, including structural context.
pub(super) fn segments(text: &str) -> Vec<Segment<'_>> {
    let mut parts = Vec::new();
    let mut cursor = 0;
    let mut units = vec![Unit::Context];
    for (event, range) in Parser::new_ext(text, Options::ENABLE_TABLES).into_offset_iter() {
        let current = *units.last().expect("root context");
        match event {
            Event::Start(Tag::Image { dest_url, .. }) if range.end > cursor => {
                let start = range.start.max(cursor);
                push(&mut parts, &text[cursor..start], current);
                parts.push(Segment {
                    text: &text[start..range.end],
                    citable: true,
                    image: Some(dest_url.into_string()),
                });
                cursor = range.end;
            }
            Event::Start(tag) => {
                let unit = match tag {
                    // Loose lists have paragraph events; tight ones don't.
                    // In either case use the list item as the addressable unit.
                    Tag::Paragraph if !matches!(current, Unit::Item) => Unit::Sentences,
                    Tag::Heading { .. } | Tag::CodeBlock(_) | Tag::TableHead | Tag::TableRow => {
                        Unit::Block
                    }
                    Tag::Item => Unit::Item,
                    Tag::BlockQuote(_) => Unit::Context,
                    _ => continue,
                };
                // Adjacent blocks can share source whitespace at a boundary.
                let start = range.start.max(cursor);
                push(&mut parts, &text[cursor..start], current);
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
                    push(&mut parts, &text[cursor..end], current);
                    cursor = end;
                    units.pop();
                }
                _ => (),
            },
            _ => (),
        }
    }
    push(&mut parts, &text[cursor..], Unit::Context);
    parts
}

fn push<'a>(parts: &mut Vec<Segment<'a>>, text: &'a str, unit: Unit) {
    let mut add = |text: &'a str| {
        parts.push(Segment {
            text,
            citable: !matches!(unit, Unit::Context) && !text.trim().is_empty(),
            image: None,
        })
    };
    if matches!(unit, Unit::Sentences) {
        text.split_sentence_bounds().for_each(add);
    } else if !text.is_empty() {
        add(text);
    }
}
