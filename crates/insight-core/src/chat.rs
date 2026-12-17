//! App-owned chat transcript items and the stream that builds them.
//!
//! Stored history and a live agent run are both normalized into
//! [`TranscriptItem`]s here. [`from_messages`] renders stored history and
//! [`RunTranscript`] folds rig's stream into the same items, keyed so a
//! committed run keeps the items the live fold emitted.

use std::collections::HashMap;

use rig::agent::MultiTurnStreamItem;
use rig::completion::{AssistantContent, Message};
use rig::message::{ToolCall, ToolResult, ToolResultContent, UserContent};
use rig::streaming::{Item, PartKind, StreamEvent};
use serde::{Deserialize, Serialize};

use crate::pipeline::SearchCoverage;
use crate::research::{Citation, DocumentPage, TextSegment};
use crate::tools::{
    FigureReference, FindOutput, ReadEvidence, ReadFigure, SearchOutput, ToolPassage,
};

/// The kind of block a [`TranscriptItem`] carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TranscriptKind {
    /// Text written by the user.
    UserText,
    /// Text written by the assistant.
    AssistantText,
    /// Reasoning the assistant showed.
    Reasoning,
    /// A tool call the assistant requested.
    ToolCall,
    /// A tool result answering a [`TranscriptKind::ToolCall`].
    ToolResult,
}

/// The complete passage shown to the agent, linked to the exact match when
/// there was one, otherwise to the whole passage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PassageRef {
    /// Target in the retained extraction.
    pub citation: Citation,
    /// Verbatim context, including the highlighted match.
    pub segments: Vec<TextSegment>,
}

/// One ranked document returned to the agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SearchPreview {
    /// Citable preview, including for filename-only hits.
    #[serde(flatten)]
    pub passage: PassageRef,
    /// Keyword matches in the indexed text, not literal occurrences.
    pub match_count: usize,
    /// Whether only part of the text was searchable.
    pub partially_indexed: bool,
}

/// What a successful research operation returned, for inspection in chat.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ToolActivity {
    /// A page of ranked documents.
    Search {
        /// Indexed document count before pagination.
        total_hits: usize,
        /// Previews in rank order.
        hits: Vec<SearchPreview>,
        /// Search completeness at the time of this call.
        coverage: SearchCoverage,
        /// Whether another page was available.
        more: bool,
    },
    /// Keyword matches in a single indexed extraction.
    Find {
        /// Whether only part of this document was indexed.
        partially_indexed: bool,
        /// Index coverage at the time of this call.
        coverage: SearchCoverage,
        /// Matches in document order.
        passages: Vec<PassageRef>,
        /// Whether another page was available.
        more: bool,
    },
    /// A bounded text read.
    Read {
        /// The returned text and its location.
        passage: PassageRef,
    },
    /// A request for an image in a retained extraction.
    Figure {
        /// Exact occurrence to open.
        figure: FigureReference,
        /// Whether the image itself accompanied the tool response.
        image_supplied: bool,
    },
    /// The catalog preview as it was when the agent listed the documents.
    List(DocumentPage),
}

/// A half-open UTF-8 byte range in a citation's immutable evidence text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CitationRange {
    /// Inclusive starting byte.
    pub start_byte: usize,
    /// Exclusive ending byte.
    pub end_byte: usize,
}

/// The assistant's quote and where the reader should open it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AnswerCitation {
    /// The wording the assistant quoted, whether verified or not.
    pub quote: String,
    /// Whether the quote exactly occurs in the bounded tool passage.
    pub verified: bool,
    /// The source and full bounds of the passage the assistant cited.
    pub citation: Citation,
    /// Every exact occurrence in the passage, or the full passage if unverified.
    pub ranges: Vec<CitationRange>,
}

/// One block of a conversation transcript.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TranscriptItem {
    /// Stable identity of the block, unique within its conversation.
    pub key: String,
    /// What the block holds.
    pub kind: TranscriptKind,
    /// Tool name for [`TranscriptKind::ToolCall`] and
    /// [`TranscriptKind::ToolResult`]; empty otherwise.
    pub name: String,
    /// The block's body: text, reasoning, tool-call arguments, or an error.
    /// Empty for a tool call whose arguments have not streamed yet.
    pub text: String,
    /// Whether the item belongs to a run that has not committed yet.
    pub provisional: bool,
    /// Whether a tool result reports a failed tool call.
    pub is_error: bool,
    /// Whether text or reasoning is currently receiving deltas.
    pub streaming: bool,
    /// Structured result for a successful tool call.
    pub activity: Option<Box<ToolActivity>>,
    /// Citations indexed by `[[insight-citation:N]]` in assistant text.
    pub answer_citations: Vec<AnswerCitation>,
}

/// One change to a conversation transcript.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ChatEvent {
    /// Add an item, or replace the item with the same key.
    ItemUpserted {
        /// The item to add or replace.
        item: TranscriptItem,
    },
    /// The run committed: the items this run appended, at their final keys.
    ///
    /// Sent once everything the turn persisted is durable, so the client can
    /// re-read the conversation list on arrival and see the new title and
    /// update time.
    RunFinished {
        /// The items the run appended, with provisional and live flags
        /// cleared. Items already committed before the run are not repeated.
        items: Vec<TranscriptItem>,
    },
    /// The run failed before committing.
    RunFailed {
        /// The failure, safe to show to the user.
        message: String,
    },
}

/// Normalize stored messages into transcript items.
///
/// Keys are `{base + message_index}-{block_index}`, where `block_index`
/// counts every content block of the message, including blocks that render
/// nothing. User text, tool results, assistant text, reasoning, and tool calls
/// render; other block kinds are skipped.
pub fn from_messages(messages: &[Message], base: usize) -> Vec<TranscriptItem> {
    normalize_messages(messages, base, Passages::default())
}

/// Normalize only the run's new messages, resolving earlier passage handles
/// from the conversation history that the model saw.
pub(crate) fn from_run_messages(history: &[Message], messages: &[Message]) -> Vec<TranscriptItem> {
    normalize_messages(messages, history.len(), Passages::from_history(history))
}

fn normalize_messages(
    messages: &[Message],
    base: usize,
    mut passages: Passages,
) -> Vec<TranscriptItem> {
    let mut items = Vec::new();
    for (message_index, message) in messages.iter().enumerate() {
        let message_key = base + message_index;
        match message {
            Message::User { content } => {
                for (block_index, block) in content.iter().enumerate() {
                    let item = match block {
                        UserContent::Text(text) => TranscriptItem {
                            key: block_key(message_key, block_index),
                            kind: TranscriptKind::UserText,
                            name: String::new(),
                            text: text.text.clone(),
                            provisional: false,
                            is_error: false,
                            streaming: false,
                            activity: None,
                            answer_citations: Vec::new(),
                        },
                        UserContent::ToolResult(result) => {
                            passages.tool_item(block_key(message_key, block_index), result, false)
                        }
                        _ => continue,
                    };
                    items.push(item);
                }
            }
            Message::Assistant(message) => {
                for (block_index, block) in message.content.iter().enumerate() {
                    let item = match block {
                        AssistantContent::Text(text) => {
                            let (text, answer_citations) = passages.render(&text.text, false);
                            TranscriptItem {
                                key: block_key(message_key, block_index),
                                kind: TranscriptKind::AssistantText,
                                name: String::new(),
                                text,
                                provisional: false,
                                is_error: false,
                                streaming: false,
                                activity: None,
                                answer_citations,
                            }
                        }
                        AssistantContent::Reasoning(reasoning) => TranscriptItem {
                            key: block_key(message_key, block_index),
                            kind: TranscriptKind::Reasoning,
                            name: String::new(),
                            text: reasoning.text.clone(),
                            provisional: false,
                            is_error: false,
                            streaming: false,
                            activity: None,
                            answer_citations: Vec::new(),
                        },
                        AssistantContent::ToolCall(call) => TranscriptItem {
                            key: block_key(message_key, block_index),
                            kind: TranscriptKind::ToolCall,
                            name: call.function.name.to_string(),
                            text: tool_call_text(call),
                            provisional: false,
                            is_error: false,
                            streaming: false,
                            activity: None,
                            answer_citations: Vec::new(),
                        },
                        _ => continue,
                    };
                    items.push(item);
                }
            }
            Message::System { .. } => {}
        }
    }
    items
}

/// Fold one agent run's stream into transcript events.
///
/// Live keys are absolute and line up with [`from_messages`] over the run's
/// committed history. Items are provisional until the run finishes.
pub struct RunTranscript {
    assistant_index: usize,
    block_count: usize,
    result_message: Option<usize>,
    result_block_count: usize,
    blocks: HashMap<usize, Option<String>>,
    calls: HashMap<String, String>,
    streaming_key: Option<String>,
    raw_text: HashMap<usize, String>,
    passages: Passages,
    items: Vec<TranscriptItem>,
}

impl RunTranscript {
    /// Start folding a run with the passages and message count of its history.
    pub fn new(history: &[Message]) -> Self {
        Self {
            assistant_index: history.len() + 1,
            block_count: 0,
            result_message: None,
            result_block_count: 0,
            blocks: HashMap::new(),
            calls: HashMap::new(),
            streaming_key: None,
            raw_text: HashMap::new(),
            passages: Passages::from_history(history),
            items: Vec::new(),
        }
    }

    /// Fold one stream item into transcript events.
    pub fn apply(&mut self, item: MultiTurnStreamItem) -> Vec<ChatEvent> {
        match item {
            MultiTurnStreamItem::StreamAssistantItem(Item::Event(event)) => self.apply_event(event),
            MultiTurnStreamItem::ToolCall { tool_call }
            | MultiTurnStreamItem::ToolExecutionCommitted { tool_call } => {
                self.tool_call_committed(&tool_call)
            }
            MultiTurnStreamItem::ToolResult { tool_result } => self.tool_result(&tool_result),
            _ => Vec::new(),
        }
    }

    fn apply_event(&mut self, event: StreamEvent) -> Vec<ChatEvent> {
        match event {
            StreamEvent::Start { part, kind, name } => {
                self.open(part.index(), kind, name.map(|name| name.to_string()))
            }
            StreamEvent::Text { part, text } => self.append_text(part.index(), &text, true),
            StreamEvent::Reasoning { part, text } => self.append_text(part.index(), &text, false),
            StreamEvent::Arguments { part, json } => self.append_arguments(part.index(), &json),
            StreamEvent::End { part, content } => self.end(part.index(), content),
        }
    }

    fn open(&mut self, part: usize, kind: PartKind, name: Option<String>) -> Vec<ChatEvent> {
        let mut events = Vec::new();
        if let Some(event) = self.clear_streaming() {
            events.push(event);
        }

        let block_index = self.start_block();
        let (key, item) = match kind {
            PartKind::Text => {
                let key = self.new_key(block_index);
                let item = self.new_item(key.clone(), TranscriptKind::AssistantText, "", "");
                (Some(key), Some(item))
            }
            PartKind::Reasoning => {
                let key = self.new_key(block_index);
                let mut item = self.new_item(key.clone(), TranscriptKind::Reasoning, "", "");
                self.streaming_key = Some(key.clone());
                item.streaming = true;
                (Some(key), Some(item))
            }
            PartKind::ToolCall => {
                let key = self.new_key(block_index);
                let item = self.new_item(
                    key.clone(),
                    TranscriptKind::ToolCall,
                    name.as_deref().unwrap_or(""),
                    "",
                );
                (Some(key), Some(item))
            }
            PartKind::Image | PartKind::Opaque => (None, None),
        };

        self.blocks.insert(part, key);
        if let Some(item) = item {
            events.push(self.upsert(item));
        }
        events
    }

    fn append_text(&mut self, part: usize, text: &str, answer: bool) -> Vec<ChatEvent> {
        let Some(Some(key)) = self.blocks.get(&part).cloned() else {
            return Vec::new();
        };
        let mut events = Vec::new();
        if self.streaming_key.as_deref() != Some(&key) {
            if let Some(event) = self.clear_streaming() {
                events.push(event);
            }
            self.streaming_key = Some(key.clone());
        }
        let rendered = answer.then(|| {
            let raw = self.raw_text.entry(part).or_default();
            raw.push_str(text);
            self.passages.render(raw, true)
        });
        if let Some(item) = self.item_mut(&key) {
            if let Some((text, citations)) = rendered {
                item.text = text;
                item.answer_citations = citations;
            } else {
                item.text.push_str(text);
            }
            item.streaming = true;
            events.push(ChatEvent::ItemUpserted { item: item.clone() });
        }
        events
    }

    fn append_arguments(&mut self, part: usize, json: &str) -> Vec<ChatEvent> {
        let Some(Some(key)) = self.blocks.get(&part).cloned() else {
            return Vec::new();
        };
        let Some(item) = self.item_mut(&key) else {
            return Vec::new();
        };
        item.text.push_str(json);
        vec![ChatEvent::ItemUpserted { item: item.clone() }]
    }

    fn end(&mut self, part: usize, content: AssistantContent) -> Vec<ChatEvent> {
        let Some(Some(key)) = self.blocks.get(&part).cloned() else {
            return Vec::new();
        };
        if self.streaming_key.as_deref() == Some(&key) {
            self.streaming_key = None;
        }
        let rendered = match &content {
            AssistantContent::Text(text) => {
                self.raw_text.remove(&part);
                Some(self.passages.render(&text.text, false))
            }
            _ => None,
        };
        let mut call_id = None;
        let updated = {
            let Some(item) = self.item_mut(&key) else {
                return Vec::new();
            };
            match content {
                AssistantContent::Text(_) => {
                    let (text, citations) = rendered.expect("ended text was rendered");
                    item.text = text;
                    item.answer_citations = citations;
                    item.streaming = false;
                }
                AssistantContent::Reasoning(reasoning) => {
                    item.text = reasoning.text;
                    item.streaming = false;
                }
                AssistantContent::ToolCall(call) => {
                    item.name = call.function.name.to_string();
                    item.text = tool_call_text(&call);
                    item.streaming = false;
                    call_id = Some(call.id.to_string());
                }
                _ => return Vec::new(),
            }
            item.clone()
        };
        if let Some(id) = call_id {
            self.calls.insert(id, key);
        }
        vec![ChatEvent::ItemUpserted { item: updated }]
    }

    fn tool_call_committed(&mut self, call: &ToolCall) -> Vec<ChatEvent> {
        let mut events = Vec::new();
        if let Some(event) = self.clear_streaming() {
            events.push(event);
        }
        let id = call.id.to_string();
        match self.calls.get(&id).cloned() {
            Some(key) => {
                if let Some(item) = self.item_mut(&key) {
                    item.name = call.function.name.to_string();
                    item.text = tool_call_text(call);
                    item.streaming = false;
                    events.push(ChatEvent::ItemUpserted { item: item.clone() });
                }
            }
            None => {
                let block_index = self.start_block();
                let key = self.new_key(block_index);
                self.calls.insert(id, key.clone());
                let item = self.new_item(
                    key,
                    TranscriptKind::ToolCall,
                    call.function.name.as_ref(),
                    &tool_call_text(call),
                );
                events.push(self.upsert(item));
            }
        }
        events
    }

    fn tool_result(&mut self, result: &ToolResult) -> Vec<ChatEvent> {
        let mut events = Vec::new();
        if let Some(event) = self.clear_streaming() {
            events.push(event);
        }

        if self.result_message.is_none() {
            self.result_message = Some(self.assistant_index + 1);
            self.result_block_count = 0;
        }
        let message_index = self
            .result_message
            .expect("tool result message index is set above");
        let block_index = self.result_block_count;
        self.result_block_count += 1;
        let item = self
            .passages
            .tool_item(block_key(message_index, block_index), result, true);
        events.push(self.upsert(item));
        events
    }

    /// Remove the live streaming flag from the item that holds it.
    pub fn clear_streaming(&mut self) -> Option<ChatEvent> {
        let key = self.streaming_key.take()?;
        let item = self.item_mut(&key)?;
        item.streaming = false;
        Some(ChatEvent::ItemUpserted { item: item.clone() })
    }

    /// Start the assistant message a new block belongs to, returning the
    /// block's index within that message.
    fn start_block(&mut self) -> usize {
        if let Some(message_index) = self.result_message.take() {
            self.assistant_index = message_index + 1;
            self.block_count = 0;
            self.blocks.clear();
            self.raw_text.clear();
        }
        let block_index = self.block_count;
        self.block_count += 1;
        block_index
    }

    fn new_key(&self, block_index: usize) -> String {
        block_key(self.assistant_index, block_index)
    }

    fn new_item(
        &self,
        key: String,
        kind: TranscriptKind,
        name: &str,
        text: &str,
    ) -> TranscriptItem {
        TranscriptItem {
            key,
            kind,
            name: name.to_string(),
            text: text.to_string(),
            provisional: true,
            is_error: false,
            streaming: false,
            activity: None,
            answer_citations: Vec::new(),
        }
    }

    fn upsert(&mut self, item: TranscriptItem) -> ChatEvent {
        match self
            .items
            .iter()
            .position(|existing| existing.key == item.key)
        {
            Some(index) => self.items[index] = item.clone(),
            None => self.items.push(item.clone()),
        }
        ChatEvent::ItemUpserted { item }
    }

    fn item_mut(&mut self, key: &str) -> Option<&mut TranscriptItem> {
        self.items.iter_mut().find(|item| item.key == key)
    }
}

fn block_key(message_index: usize, block_index: usize) -> String {
    format!("{message_index}-{block_index}")
}

/// The text of a tool call: its invalid arguments verbatim when parsing kept
/// them, otherwise its arguments as pretty-printed JSON.
fn tool_call_text(call: &ToolCall) -> String {
    match &call.function.invalid_arguments {
        Some(raw) => raw.clone(),
        None => pretty_json(&serde_json::Value::Object(call.function.arguments.clone())),
    }
}

const MODEL_CITATION_START: &str = "[[cite:";
const MODEL_CITATION_END: &str = "]]";
const APP_CITATION_START: &str = "[[insight-citation:";

#[derive(Deserialize)]
struct ModelCitation {
    passage: String,
    quote: String,
}

struct CitablePassage {
    citation: Citation,
    text: String,
}

#[derive(Default)]
struct Passages(HashMap<String, CitablePassage>);

impl Passages {
    fn from_history(messages: &[Message]) -> Self {
        let mut passages = Self::default();
        for message in messages {
            if let Message::User { content } = message {
                for block in content {
                    if let UserContent::ToolResult(result) = block {
                        passages.collect(result);
                    }
                }
            }
        }
        passages
    }

    fn tool_item(&mut self, key: String, result: &ToolResult, provisional: bool) -> TranscriptItem {
        TranscriptItem {
            key,
            kind: TranscriptKind::ToolResult,
            name: result.name.to_string(),
            text: if result.is_error {
                tool_error_text(&result.content)
            } else {
                String::new()
            },
            provisional,
            is_error: result.is_error,
            streaming: false,
            activity: self.collect(result).map(Box::new),
            answer_citations: Vec::new(),
        }
    }

    /// Register whole passages for answer citations, but keep the tool's own
    /// narrower search match as its activity link when there is one.
    fn collect(&mut self, result: &ToolResult) -> Option<ToolActivity> {
        if result.is_error {
            return None;
        }
        let [ToolResultContent::Json { value }, rest @ ..] = result.content.as_slice() else {
            panic!("a successful research tool must return structured output");
        };
        Some(match result.name.as_ref() {
            "search_collection" => {
                let output = SearchOutput::deserialize(value).expect("invalid search result");
                ToolActivity::Search {
                    total_hits: output.total_hits,
                    hits: output
                        .hits
                        .into_iter()
                        .map(|hit| SearchPreview {
                            passage: self.record(hit.passage),
                            match_count: hit.match_count,
                            partially_indexed: hit.partially_indexed,
                        })
                        .collect(),
                    coverage: output.coverage,
                    more: output.next_offset.is_some(),
                }
            }
            "find_in_document" => {
                let output = FindOutput::deserialize(value).expect("invalid find result");
                ToolActivity::Find {
                    partially_indexed: output.partially_indexed,
                    coverage: output.coverage,
                    passages: output
                        .passages
                        .into_iter()
                        .map(|passage| self.record(passage))
                        .collect(),
                    more: output.next_offset.is_some(),
                }
            }
            "read_document" => match ReadEvidence::deserialize(value).expect("invalid read result")
            {
                ReadEvidence::Passage(passage) => ToolActivity::Read {
                    passage: self.record(passage),
                },
                ReadEvidence::Figure(ReadFigure { figure, .. }) => ToolActivity::Figure {
                    figure,
                    image_supplied: rest
                        .iter()
                        .any(|part| matches!(part, ToolResultContent::Image(_))),
                },
            },
            "list_documents" => ToolActivity::List(
                DocumentPage::deserialize(value).expect("invalid document listing"),
            ),
            name => panic!("unexpected research tool: {name}"),
        })
    }

    fn record(&mut self, ToolPassage { handle, passage }: ToolPassage) -> PassageRef {
        self.0.insert(
            handle,
            CitablePassage {
                citation: passage.citation.clone(),
                text: passage.text(),
            },
        );
        PassageRef {
            citation: passage
                .quote()
                .map(|(citation, _)| citation)
                .unwrap_or(passage.citation),
            segments: passage.segments,
        }
    }

    fn resolve(&self, model: ModelCitation) -> Option<AnswerCitation> {
        let passage = self.0.get(&model.passage)?;
        let citation = passage.citation.clone();
        let mut ranges = Vec::new();
        if let Some(first) = model.quote.chars().next() {
            let mut cursor = 0;
            while let Some(found) = passage.text[cursor..].find(&model.quote) {
                let start = cursor + found;
                ranges.push(CitationRange {
                    start_byte: citation.start_byte + start,
                    end_byte: citation.start_byte + start + model.quote.len(),
                });
                // Advance by one character, not the quote length, so overlapping
                // occurrences are included without slicing within a code point.
                cursor = start + first.len_utf8();
            }
        }
        let verified = !ranges.is_empty();
        if !verified && citation.start_byte < citation.end_byte {
            ranges.push(CitationRange {
                start_byte: citation.start_byte,
                end_byte: citation.end_byte,
            });
        }
        Some(AnswerCitation {
            quote: model.quote,
            verified,
            citation,
            ranges,
        })
    }

    fn render(&self, mut remaining: &str, streaming: bool) -> (String, Vec<AnswerCitation>) {
        let mut text = String::new();
        let mut citations = Vec::new();
        while let Some((prose, payload)) = remaining.split_once(MODEL_CITATION_START) {
            push_prose(&mut text, prose);
            let mut json = serde_json::Deserializer::from_str(payload).into_iter::<ModelCitation>();
            // Parse a JSON value first: the quote itself can contain `]]`.
            match json.next() {
                Some(Ok(model)) => {
                    let suffix = payload[json.byte_offset()..].trim_start();
                    if let Some(after) = suffix.strip_prefix(MODEL_CITATION_END) {
                        if let Some(citation) = self.resolve(model) {
                            text.push_str(&format!("{APP_CITATION_START}{}]]", citations.len()));
                            citations.push(citation);
                        }
                        remaining = after;
                        continue;
                    }
                    if streaming && MODEL_CITATION_END.starts_with(suffix) {
                        return (text, citations);
                    }
                }
                Some(Err(error)) if streaming && error.is_eof() => return (text, citations),
                _ => {}
            }
            // Drop malformed markers; resume at their closing delimiter if present.
            let Some((_, after)) = payload.split_once(MODEL_CITATION_END) else {
                return (text, citations);
            };
            remaining = after;
        }
        if streaming {
            // A marker (or a reserved app placeholder) may start in this delta
            // and finish in the next. Don't flash its prefix as ordinary text.
            if let Some(prefix) = [MODEL_CITATION_START, APP_CITATION_START]
                .into_iter()
                .flat_map(|opener| (1..opener.len()).map(move |end| &opener[..end]))
                .filter(|prefix| remaining.ends_with(prefix))
                .max_by_key(|prefix| prefix.len())
            {
                remaining = &remaining[..remaining.len() - prefix.len()];
            }
        }
        push_prose(&mut text, remaining);
        (text, citations)
    }
}

fn push_prose(text: &mut String, prose: &str) {
    // Only the app can emit link tokens, not the model's prose.
    text.push_str(&prose.replace(APP_CITATION_START, "[\\[insight-citation:"));
}

/// Report the failure message without dumping tool data into the conversation.
fn tool_error_text(content: &[ToolResultContent]) -> String {
    content
        .iter()
        .filter_map(|part| match part {
            ToolResultContent::Text(text) => Some(text.text.clone()),
            ToolResultContent::Json { .. } | ToolResultContent::Image(_) => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn pretty_json(value: &serde_json::Value) -> String {
    serde_json::to_string_pretty(value).expect("a JSON value always serializes")
}

#[cfg(test)]
mod tests {
    use super::*;
    use rig::completion::AssistantMessage;
    use rig::message::{CallId, ToolFunction, ToolName};
    use serde_json::json;

    #[test]
    fn transcript_wire_shape_is_stable() {
        assert_eq!(
            serde_json::to_value(TranscriptKind::ToolCall).unwrap(),
            json!("tool_call")
        );
        assert_eq!(
            serde_json::to_value(TranscriptKind::ToolResult).unwrap(),
            json!("tool_result")
        );

        let item = TranscriptItem {
            key: "1-0".into(),
            kind: TranscriptKind::ToolCall,
            name: "search_collection".into(),
            text: "{\"query\":\"climate\"}".into(),
            provisional: true,
            is_error: false,
            streaming: false,
            activity: None,
            answer_citations: Vec::new(),
        };
        let item_json = json!({
            "key": "1-0",
            "kind": "tool_call",
            "name": "search_collection",
            "text": "{\"query\":\"climate\"}",
            "provisional": true,
            "is_error": false,
            "streaming": false,
            "activity": null,
            "answer_citations": [],
        });
        assert_eq!(serde_json::to_value(&item).unwrap(), item_json);

        assert_eq!(
            serde_json::to_value(ChatEvent::ItemUpserted { item: item.clone() }).unwrap(),
            json!({ "type": "item_upserted", "item": item_json })
        );
        assert_eq!(
            serde_json::to_value(ChatEvent::RunFinished {
                items: vec![item.clone()]
            })
            .unwrap(),
            json!({ "type": "run_finished", "items": [item_json] })
        );
        assert_eq!(
            serde_json::to_value(ChatEvent::RunFailed {
                message: "boom".into()
            })
            .unwrap(),
            json!({ "type": "run_failed", "message": "boom" })
        );
    }

    #[test]
    fn a_stored_figure_read_links_to_its_exact_occurrence() {
        let messages = [Message::User {
            content: vec![UserContent::ToolResult(ToolResult {
                call: CallId::from_wire("figure-1"),
                name: ToolName::new("read_document").unwrap(),
                content: vec![ToolResultContent::Json {
                    value: json!({
                        "figure": { "collection_id": "col", "document_id": "source", "revision": "artifact", "occurrence": 2 },
                        "description": "Figure 2 of the extraction."
                    }),
                }],
                is_error: false,
            })],
        }];
        let items = from_messages(&messages, 0);
        assert_eq!(
            items[0].activity.as_deref(),
            Some(&ToolActivity::Figure {
                image_supplied: false,
                figure: FigureReference {
                    collection_id: "col".into(),
                    document_id: "source".into(),
                    revision: "artifact".into(),
                    occurrence: 2,
                },
            })
        );
    }

    #[test]
    fn stored_tool_call_and_result_normalize() {
        let call = ToolCall::new(
            CallId::from_wire("call-1"),
            ToolFunction::new(
                ToolName::new("search_collection").unwrap(),
                serde_json::json!({ "query": "climate" }),
            ),
        );
        let result = ToolResult {
            call: call.id.clone(),
            name: call.function.name.clone(),
            content: vec![
                ToolResultContent::text("first line"),
                ToolResultContent::Json {
                    value: serde_json::json!({ "hits": 0 }),
                },
            ],
            is_error: true,
        };
        let messages = vec![
            Message::user("What do the reports say?"),
            Message::Assistant(AssistantMessage::new(vec![AssistantContent::ToolCall(
                call,
            )])),
            Message::User {
                content: vec![UserContent::ToolResult(result)],
            },
            Message::assistant("No matching passages."),
        ];

        let items = from_messages(&messages, 0);
        assert_eq!(items.len(), 4);

        assert_eq!(items[0].key, "0-0");
        assert_eq!(items[0].kind, TranscriptKind::UserText);
        assert_eq!(items[0].text, "What do the reports say?");

        assert_eq!(items[1].key, "1-0");
        assert_eq!(items[1].kind, TranscriptKind::ToolCall);
        assert_eq!(items[1].name, "search_collection");
        assert_eq!(items[1].text, "{\n  \"query\": \"climate\"\n}");

        assert_eq!(items[2].key, "2-0");
        assert_eq!(items[2].kind, TranscriptKind::ToolResult);
        assert_eq!(items[2].name, "search_collection");
        assert_eq!(items[2].text, "first line");
        assert!(items[2].is_error);

        assert_eq!(items[3].key, "3-0");
        assert_eq!(items[3].kind, TranscriptKind::AssistantText);
        assert_eq!(items[3].text, "No matching passages.");

        assert!(items.iter().all(|item| !item.provisional));
        assert!(items.iter().all(|item| !item.streaming));
    }

    #[test]
    fn exact_quotes_find_overlapping_utf8_ranges_and_allow_json_delimiters() {
        let passage_text = "ééé \"a]]\"\nline";
        let tool_result = Message::User {
            content: vec![UserContent::ToolResult(ToolResult {
                call: CallId::from_wire("read-1"),
                name: ToolName::new("read_document").unwrap(),
                content: vec![ToolResultContent::Json {
                    value: json!({
                        "handle": "p0-1",
                        "citation": {
                            "collection_id": "collection",
                            "document_id": "document",
                            "document_name": "Source.pdf",
                            "revision": "root",
                            "start_byte": 20,
                            "end_byte": 20 + passage_text.len(),
                        },
                        "segments": [{"text": passage_text, "highlight": false}],
                        "total_bytes": 100,
                        "has_more_before": true,
                        "has_more_after": true,
                        "figures": [],
                    }),
                }],
                is_error: false,
            })],
        };
        let items = from_messages(
            &[
                tool_result,
                Message::assistant(
                    r#"Overlapping [[cite:{"passage":"p0-1","quote":"éé"}]]. Escaped [[cite:{"passage":"p0-1","quote":"\"a]]\"\nline"}]]."#,
                ),
            ],
            0,
        );
        let answer = &items[1];
        assert_eq!(
            answer.text,
            "Overlapping [[insight-citation:0]]. Escaped [[insight-citation:1]]."
        );
        let wire = serde_json::to_value(answer).unwrap();
        let citations = wire["answer_citations"].as_array().unwrap();
        assert_eq!(citations.len(), 2);
        assert_eq!(citations[0]["verified"], true);
        assert_eq!(citations[0]["quote"], "éé");
        assert_eq!(citations[0]["citation"]["revision"], "root");
        assert_eq!(citations[0]["citation"]["start_byte"], 20);
        assert_eq!(
            citations[0]["ranges"],
            json!([
                {"start_byte": 20, "end_byte": 24},
                {"start_byte": 22, "end_byte": 26},
            ])
        );
        assert_eq!(citations[1]["verified"], true);
        assert_eq!(citations[1]["quote"], "\"a]]\"\nline");
        assert_eq!(
            citations[1]["ranges"],
            json!([{"start_byte": 27, "end_byte": 20 + passage_text.len()}])
        );
    }
}
