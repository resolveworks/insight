//! Rig keeps structured research results in history. Only the outgoing model
//! request gets the compact text version, including results from earlier turns.

use std::fmt::Write;
use std::sync::Arc;

use rig::agent::{AgentHook, DispatchAction, DispatchEvent, HookContext};
use rig::message::{Message, ToolResult, ToolResultContent, UserContent};
use rig_core::effect::EffectKind;
use serde::Deserialize;

use super::{BrowseOutput, FindOutput, Passage, ReadFigure, ReadOutput, SearchOutput};
use crate::pipeline::SearchState;

pub(crate) enum ResultData {
    Search(SearchOutput),
    Find(FindOutput),
    Read(ReadOutput),
    Image(ReadFigure),
    Browse(BrowseOutput),
}

impl ResultData {
    pub(crate) fn decode(result: &ToolResult) -> Self {
        let ToolResultContent::Json { value } = &result.content[0] else {
            panic!("a successful research tool must return structured output");
        };
        match result.name.as_ref() {
            "search_collection" => {
                Self::Search(SearchOutput::deserialize(value).expect("invalid search result"))
            }
            "find_in_document" => {
                Self::Find(FindOutput::deserialize(value).expect("invalid find result"))
            }
            "read_document" => {
                Self::Read(ReadOutput::deserialize(value).expect("invalid read result"))
            }
            "view_image" => {
                Self::Image(ReadFigure::deserialize(value).expect("invalid image result"))
            }
            "browse_collection" => {
                Self::Browse(BrowseOutput::deserialize(value).expect("invalid listing"))
            }
            name => panic!("unexpected research tool: {name}"),
        }
    }

    fn text(self) -> String {
        let mut text = String::new();
        let (next, end) = match self {
            Self::Browse(list) => {
                writeln!(
                    text,
                    "Documents: {} ({} shown)",
                    list.page.total,
                    list.sources.len()
                )
                .unwrap();
                let coverage = list.page.coverage;
                if coverage.catalog != SearchState::Ready {
                    text.push_str("The listing may be incomplete or out of date.\n");
                }
                if coverage.unnamed > 0 {
                    writeln!(text, "Documents awaiting filenames: {}.", coverage.unnamed).unwrap();
                }
                for (id, _, name) in list.documents() {
                    writeln!(text, "[{id}] {name}").unwrap();
                }
                (list.page.next_offset, "End of listing.")
            }
            Self::Search(page) => {
                writeln!(
                    text,
                    "Matching documents: {} ({} shown)",
                    page.total_hits,
                    page.hits.len()
                )
                .unwrap();
                let coverage = page.coverage;
                write_index_warning(&mut text, coverage.evidence);
                if coverage.unnamed > 0 || coverage.waiting > 0 {
                    writeln!(
                        text,
                        "Not searchable yet: {} awaiting filenames, {} awaiting content.",
                        coverage.unnamed, coverage.waiting
                    )
                    .unwrap();
                }
                if coverage.partial > 0 {
                    writeln!(text, "Partially indexed documents in the collection: {}. Search can miss text beyond the indexed portion.", coverage.partial).unwrap();
                }
                for hit in page.hits {
                    if hit.partially_indexed {
                        writeln!(text, "Document [{}] is only partially indexed.", hit.source)
                            .unwrap();
                    }
                    write_source(&mut text, hit.source, hit.passage);
                }
                (page.next_offset, "End of search results.")
            }
            Self::Find(page) => {
                writeln!(text, "Matches on this page: {}", page.passages.len()).unwrap();
                write_index_warning(&mut text, page.coverage.evidence);
                if page.partially_indexed {
                    text.push_str("Only part of this document is indexed. Use read_document to check the full text.\n");
                }
                for passage in page.passages {
                    write_source(&mut text, page.source, passage);
                }
                (page.next_offset, "End of matches.")
            }
            Self::Read(ReadOutput { source, passage }) => {
                let next = passage.has_more_after.then_some(passage.citation.end_byte);
                write_source(&mut text, source, passage);
                (next, "End of document.")
            }
            Self::Image(image) => return format!("[{}] {}", image.handle, image.description),
        };
        match next {
            Some(offset) => write!(text, "next_offset: {offset}").unwrap(),
            None => text.push_str(end),
        }
        text
    }
}

fn write_index_warning(text: &mut String, state: SearchState) {
    if state != SearchState::Ready {
        text.push_str("The search index may be incomplete or out of date.\n");
    }
}

fn write_source(text: &mut String, id: usize, passage: Passage) {
    let citation = passage.citation;
    writeln!(
        text,
        "<source id=\"{id}\" name={:?} offset=\"{}\">",
        citation.file_name, citation.start_byte
    )
    .unwrap();
    for segment in passage.segments {
        if let Some(handle) = segment.handle {
            if !text.ends_with('\n') {
                text.push('\n');
            }
            write!(text, "[{handle}] ").unwrap();
        }
        text.push_str(if segment.image.is_some() {
            "Image"
        } else {
            &segment.text
        });
    }
    if !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str("</source>\n");
}

pub(crate) struct ModelTools;

impl AgentHook for ModelTools {
    async fn on_dispatch(&self, _: &HookContext, event: DispatchEvent<'_>) -> DispatchAction {
        let EffectKind::Completion { request, stream } = event.kind else {
            return DispatchAction::Proceed;
        };
        let mut request = (**request).clone();
        for message in &mut request.chat_history {
            if !matches!(message.as_ref(), Message::User { .. }) {
                continue;
            }
            let Message::User { content } = Arc::make_mut(message) else {
                unreachable!()
            };
            for block in content {
                if let UserContent::ToolResult(result) = block {
                    if !result.is_error {
                        result.content[0] =
                            ToolResultContent::text(ResultData::decode(result).text());
                    }
                }
            }
        }
        DispatchAction::Patch(EffectKind::Completion {
            request: request.into(),
            stream: *stream,
        })
    }
}
