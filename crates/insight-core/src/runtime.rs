//! Rig-based agent runtime.
//!
//! [`send_message`] drives a rig agent over the source tools
//! ([`crate::tools`]) with [`crate::memory::FileConversationMemory`] persistence,
//! streaming app-owned [`ChatEvent`]s built by [`RunTranscript`]. A conversation
//! belongs to one collection. Each run receives its live scope and coverage
//! alongside any verified terms sampled when the conversation was created.

use std::collections::BTreeMap;
use std::str::FromStr;

use anyhow::{anyhow, Context, Result};
use futures::StreamExt;
use iroh_docs::NamespaceId;
use rig::agent::{AgentBuilder, MultiTurnStreamItem};
use rig::completion::{Document, Message};
use rig_core::{operation::Completion, DynModel};
use tokio_util::sync::CancellationToken;

use crate::chat::{from_run_messages, ChatEvent, RunTranscript, TranscriptItem, TranscriptKind};
#[cfg(test)]
use crate::config::Settings;
use crate::memory::ConversationMeta;
use crate::pipeline::{SearchCoverage, SearchState};
use crate::providers;
use crate::research::Research;
use crate::search::TermFrequency;
use crate::tools::{self, ToolState};
use crate::AppState;

/// System prompt snapshotted when a conversation is created. The collection's
/// context arrives separately as run documents on every turn.
pub const BASE_SYSTEM_PROMPT: &str = r#"You are a research assistant helping journalists investigate document collections.

All tools are scoped to the conversation's collection — the "active collection" described in the context documents. Documents outside that collection do not exist for you.

The collection terms are a snapshot from the start of this conversation. Use them for orientation only, not as evidence or a limit on what to search. Your tools access the current collection.

Tell a clear, concise story at the level of detail the question warrants. It should make sense without opening the documents. When several documents are needed to establish a finding, or they disagree, cite the key evidence from each side.

Use `search_collection` for ranked documents with one preview each, `find_in_document` to page through keyword matches in one indexed document, and `read_document` for surrounding text or figures. Use the latest coverage from `search_collection`, `find_in_document` and `list_documents` to qualify your findings. If a search tool fails or reports incomplete coverage, say what was and was not checked; no matches are not proof that the collection has no evidence. Note relevant extraction failures, gaps or contradictions worth pursuing.

Place a short, clickable quote immediately beside each important sourced claim, even when the claim is a paraphrase. In your written answer use this inline syntax: [[cite:{"passage":"p0-1","quote":"exact wording from the source"}]]. The app displays the quote; don't repeat it in the prose just to cite it. Use a real `handle` from a search preview, find result or text read in this conversation. Copy a short, continuous quote verbatim from that handle's passage (its `segments` are consecutive parts of the text); keep case, punctuation, and whitespace unchanged, escaping characters only as JSON requires. Never invent handles, quote text outside the named passage, or calculate byte offsets for a citation."#;

/// Maximum tool-call iterations per user message.
const MAX_TURNS: usize = 100;

/// How many of the collection's most common terms the context document shows.
const COLLECTION_TERMS_LIMIT: usize = 50;

/// The text of the scope document attached to every agent run.
fn format_scope_document(collection_name: &str, coverage: SearchCoverage) -> String {
    fn describe(state: SearchState) -> &'static str {
        match state {
            SearchState::Ready => "ready",
            SearchState::Checking => "being checked (coverage not yet verified)",
            SearchState::Updating => "updating (results may be incomplete)",
            SearchState::Incomplete => "incomplete (results may be missing or out of date)",
        }
    }

    let catalog = describe(coverage.catalog);
    let evidence = describe(coverage.evidence);
    let SearchCoverage {
        unnamed,
        waiting,
        partial,
        ..
    } = coverage;
    format!(
        "You are working in collection \"{collection_name}\". All tools only cover this collection.\n\n\
         On this device, the document catalog is {catalog} and evidence search is {evidence}. Known counts: {unnamed} members awaiting a membership record, {waiting} active documents awaiting selected content, and {partial} active documents only partially indexed because of the search engine's token limit. Counts may be unknown or incomplete while coverage isn't ready; zero known does not rule out more. Collection search and in-document find cannot reliably discover text beyond the index limit or content that has not synced.\n\n\
         Use the latest tool coverage to qualify findings. Collection search and listing totals describe the local index snapshot, not the whole collection. If a search tool fails or reports incomplete coverage, say so rather than concluding that evidence doesn't exist. Only `read_document` can read through the entire locally available extraction regardless of index coverage."
    )
}

/// Start an empty conversation with the current collection terms as saved context.
/// Returns `None` if the collection is not stored locally.
pub async fn create_conversation(
    state: &AppState,
    namespace: NamespaceId,
    conversation_id: &str,
    system_prompt: &str,
) -> Result<Option<ConversationMeta>> {
    // Removal must not delete the collection's conversations between checking
    // membership and writing the private snapshot.
    let _admin = state.collection_admin.enter().await?;
    if !state.storage.collection_exists(namespace).await? {
        return Ok(None);
    }

    let collection_id = namespace.to_string();
    let terms = match state
        .research()
        .collection_terms(&collection_id, COLLECTION_TERMS_LIMIT)
        .await
    {
        Ok(terms) => terms.map(|terms| format_collection_terms(&terms)),
        Err(_) => {
            log::warn!("Collection term context is unavailable");
            None
        }
    };
    let meta = state
        .memory
        .create(&collection_id, conversation_id, system_prompt, terms)
        .await?;
    Ok(Some(meta))
}

/// Term counts grouped like `count: term term`, most frequent group first.
fn format_collection_terms(terms: &[TermFrequency]) -> String {
    if terms.is_empty() {
        return "The collection has no indexed terms yet.".to_string();
    }
    let mut groups = BTreeMap::<u64, Vec<&str>>::new();
    for term in terms {
        groups.entry(term.doc_count).or_default().push(&term.term);
    }
    let lines = groups
        .iter()
        .rev()
        .map(|(count, terms)| format!("{count}: {}", terms.join(" ")))
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "The most common indexed terms by source frequency, each count followed by the terms found in that many sources. Use them as search hints, not as evidence of what is or isn't in the collection.\n\n{lines}"
    )
}

/// Send a user message to a conversation and stream the agent's response.
///
/// The run emits the user's item, then [`ChatEvent`]s as the agent produces
/// them, and ends with [`ChatEvent::RunFinished`] carrying the items this run
/// appended. That event is the commit: the turn's messages, its `updated`
/// time, and the title from the first committed user message are all persisted
/// before it is sent. A stream error ends the run and is returned as `Err`, so
/// the caller owns the single failure event on the channel. Cancelling `cancel`
/// while streaming drops the stream, records nothing, and returns `Ok(())`
/// after an empty [`ChatEvent::RunFinished`].
pub async fn send_message(
    state: &AppState,
    collection_id: &str,
    conversation_id: &str,
    message: String,
    on_event: impl Fn(ChatEvent) + Send + 'static,
    cancel: CancellationToken,
) -> Result<()> {
    send_message_with_model(
        state,
        collection_id,
        conversation_id,
        message,
        build_configured_model,
        on_event,
        cancel,
    )
    .await
}

/// Read provider settings and construct the configured model and its
/// native-image capability.
fn build_configured_model(state: &AppState) -> Result<providers::BuiltModel> {
    let settings = state.settings.load().context("failed to load settings")?;
    let provider = settings
        .provider
        .ok_or_else(|| anyhow!("no chat provider configured"))?;
    providers::build_model_with_capabilities(&provider)
        .map_err(|e| anyhow!("failed to build chat model: {e}"))
}

/// Build the fully-configured agent for one conversation run.
///
/// The tools own live handles to the index and storage plus the run's
/// collection.
fn build_agent(
    state: &AppState,
    collection_id: &str,
    conversation_id: &str,
    system_prompt: String,
    model: DynModel<Completion>,
    native_images: bool,
    history_len: usize,
) -> Result<rig::Agent> {
    let tool_state = ToolState::new(state, collection_id.to_string(), native_images, history_len);
    Ok(AgentBuilder::new(model)
        .preamble(system_prompt)
        .tool(tools::SearchCollection::new(tool_state.clone()))
        .tool(tools::FindInDocument::new(tool_state.clone()))
        .tool(tools::ReadDocument::new(tool_state.clone()))
        .tool(tools::ListDocuments::new(tool_state))
        .memory(state.memory.store(collection_id, conversation_id)?)
        .conversation(conversation_id)
        .default_max_turns(MAX_TURNS)
        .build())
}

/// Load the conversation and drive its agent run, with model construction
/// injected so tests exercise the same path without provider settings.
async fn send_message_with_model(
    state: &AppState,
    collection_id: &str,
    conversation_id: &str,
    message: String,
    build_model: impl FnOnce(&AppState) -> Result<providers::BuiltModel>,
    on_event: impl Fn(ChatEvent) + Send + 'static,
    cancel: CancellationToken,
) -> Result<()> {
    let meta = state
        .memory
        .load_meta(collection_id, conversation_id)
        .await
        .map_err(|e| anyhow!("failed to load conversation meta: {e}"))?
        .ok_or_else(|| anyhow!("conversation not found: {collection_id}/{conversation_id}"))?;

    let namespace_id = NamespaceId::from_str(collection_id)
        .map_err(|_| anyhow!("invalid collection id: {collection_id}"))?;
    let exists = state.storage.collection_exists(namespace_id).await?;
    let metadata = state.storage.get_collection_metadata(namespace_id).await?;
    anyhow::ensure!(exists, "collection not found: {collection_id}");
    let collection_name =
        metadata.map_or_else(|| collection_id.to_string(), |metadata| metadata.name);

    let providers::BuiltModel {
        model,
        native_images,
    } = build_model(state)?;
    let initial_history = load_history(state, collection_id, conversation_id).await?;
    let base = initial_history.len();
    on_event(ChatEvent::ItemUpserted {
        item: user_item(base, &message),
    });

    let agent = build_agent(
        state,
        collection_id,
        conversation_id,
        meta.system_prompt,
        model,
        native_images,
        base,
    )?;
    let coverage = Research::for_app(state)
        .search_coverage(collection_id)
        .await;
    let mut documents = vec![Document {
        id: "active_collection".to_string(),
        text: format_scope_document(&collection_name, coverage),
        additional_props: Default::default(),
    }];
    if let Some(text) = meta.collection_terms {
        documents.push(Document {
            id: "collection_terms".to_string(),
            text,
            additional_props: Default::default(),
        });
    }
    let mut stream = agent.prompt(message.as_str()).documents(documents).stream();
    let mut transcript = RunTranscript::new(&initial_history);
    let mut final_messages = None;

    loop {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                // Dropping the stream aborts the run.
                on_event(ChatEvent::RunFinished { items: Vec::new() });
                return Ok(());
            }
            item = stream.next() => {
                let Some(item) = item else { break };
                match item {
                    Ok(item) => {
                        if let MultiTurnStreamItem::FinalResponse(response) = &item {
                            final_messages = Some(response.messages.clone());
                        }
                        for event in transcript.apply(item) {
                            on_event(event);
                        }
                        if final_messages.is_some() {
                            break;
                        }
                    }
                    Err(e) => return Err(anyhow!("agent stream failed: {e}")),
                }
            }
        }
    }

    let final_messages =
        final_messages.ok_or_else(|| anyhow!("agent stream ended without a final response"))?;
    let items = from_run_messages(&initial_history, &final_messages);

    // Everything this turn persisted is durable before the commit event: the
    // client re-reads the conversation list when it arrives.
    let first_message = initial_history.is_empty().then_some(message.as_str());
    state
        .memory
        .record_completed_turn(collection_id, conversation_id, first_message)
        .await
        .context("failed to update conversation metadata")?;

    on_event(ChatEvent::RunFinished { items });

    Ok(())
}

/// The transcript item for a user message about to be sent.
fn user_item(base: usize, text: &str) -> TranscriptItem {
    TranscriptItem {
        key: format!("{base}-0"),
        kind: TranscriptKind::UserText,
        name: String::new(),
        text: text.to_string(),
        provisional: true,
        is_error: false,
        streaming: false,
        activity: None,
        answer_citations: Vec::new(),
    }
}

/// Load the message history for a conversation from memory.
async fn load_history(
    state: &AppState,
    collection_id: &str,
    conversation_id: &str,
) -> Result<Vec<Message>> {
    state
        .memory
        .load(collection_id, conversation_id)
        .await
        .map_err(|e| anyhow!("failed to load conversation history: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::ToolActivity;
    use crate::chat::{from_messages, CitationRange};
    use crate::memory::{ConversationSummary, FileConversationMemory, DEFAULT_TITLE};
    use rig::completion::message::AssistantContent;
    use rig::completion::Usage;
    use rig::message::{
        CallId, DocumentSourceKind, Image, ToolName, ToolResult, ToolResultContent, UserContent,
    };
    use rig::test_utils::{mock_final, MockCompletionModel, MockStreamEvent};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    use tokio::sync::Notify;

    /// A minimal AppState over a temp directory (real storage/search, no
    /// network).
    async fn test_state() -> (tempfile::TempDir, AppState) {
        let temp_dir = tempfile::tempdir().unwrap();
        let config = crate::Config {
            data_dir: temp_dir.path().to_path_buf(),
            iroh_dir: temp_dir.path().join("iroh"),
            search_dir: temp_dir.path().join("search"),
            conversations_dir: temp_dir.path().join("conversations"),
            settings_file: temp_dir.path().join("settings.json"),
        };
        std::fs::create_dir_all(&config.iroh_dir).unwrap();
        std::fs::create_dir_all(&config.search_dir).unwrap();
        let (state, _rx) = AppState::new(config).await.unwrap();
        (temp_dir, state)
    }

    /// Create a real collection and a conversation belonging to it.
    async fn setup_conversation(
        state: &AppState,
        conversation_id: &str,
        collection_name: &str,
        system_prompt: &str,
    ) -> String {
        let (namespace_id, _) = state
            .storage
            .create_collection(collection_name)
            .await
            .unwrap();
        create_conversation(state, namespace_id, conversation_id, system_prompt)
            .await
            .unwrap()
            .unwrap();
        namespace_id.to_string()
    }

    /// A streaming mock turn that answers with plain text.
    fn text_stream_turn(text: &str) -> Vec<MockStreamEvent> {
        vec![
            MockStreamEvent::text(text),
            MockStreamEvent::FinalResponse(mock_final(Usage::new())),
        ]
    }

    /// A streaming mock turn with reasoning and a tool call whose arguments
    /// arrive over several deltas.
    fn tool_call_stream_turn() -> Vec<MockStreamEvent> {
        tool_call_stream_turn_for("climate")
    }

    /// A streaming mock turn that asks `search_collection` for `query`.
    fn tool_call_stream_turn_for(query: &str) -> Vec<MockStreamEvent> {
        vec![
            MockStreamEvent::reasoning_delta("I should search the collection."),
            MockStreamEvent::tool_call_name_delta("call-1", "search_collection"),
            MockStreamEvent::tool_call_arguments_delta("call-1", "{\"query\":"),
            MockStreamEvent::tool_call_arguments_delta("call-1", format!("\"{query}\"")),
            MockStreamEvent::tool_call_arguments_delta("call-1", "}"),
            MockStreamEvent::tool_call_end("call-1"),
            MockStreamEvent::FinalResponse(mock_final(Usage::new())),
        ]
    }

    fn mock_model(
        model: MockCompletionModel,
    ) -> impl FnOnce(&AppState) -> Result<providers::BuiltModel> {
        |_| {
            Ok(providers::BuiltModel {
                model: model.erase(),
                native_images: false,
            })
        }
    }

    /// The text of one run document sent with the probe's first completion
    /// request.
    fn first_document_text(probe: &MockCompletionModel, id: &str) -> String {
        let requests = probe.requests();
        let request = requests.first().expect("one completion request");
        rig::test_utils::sent_documents(request)
            .into_iter()
            .find(|(document_id, _)| document_id == id)
            .map(|(_, text)| text)
            .expect("document injected as run context")
    }

    /// The text of the `active_collection` run document sent with the probe's
    /// first completion request.
    fn first_scope_text(probe: &MockCompletionModel) -> String {
        first_document_text(probe, "active_collection")
    }

    /// Send one message and return the collection-term context the model saw.
    async fn terms_sent(state: &AppState, collection_id: &str, conversation_id: &str) -> String {
        let probe = MockCompletionModel::from_stream_turns([text_stream_turn("ok")]);
        let requests = probe.clone();
        send_message_with_model(
            state,
            collection_id,
            conversation_id,
            "summarize".into(),
            mock_model(probe),
            |_| {},
            CancellationToken::new(),
        )
        .await
        .unwrap();
        first_document_text(&requests, "collection_terms")
    }

    /// Collections that existed before startup are watched and their live
    /// sync is resumed, so collections previously shared or joined sync again
    /// after a restart.
    #[tokio::test]
    async fn startup_resumes_live_sync_for_existing_collections() {
        let (_tmp, state) = test_state().await;
        let (collection_id, _) = state
            .storage
            .create_collection("Shared Before Restart")
            .await
            .unwrap();

        assert!(
            !state
                .storage
                .collection_sharing_status(collection_id)
                .await
                .unwrap()
                .sync_running
        );

        state.restore_configs_from_settings().await.unwrap();

        assert!(
            state
                .storage
                .collection_sharing_status(collection_id)
                .await
                .unwrap()
                .sync_running
        );
    }

    #[tokio::test]
    async fn send_message_happy_path_persists_and_emits() {
        let (_tmp, state) = test_state().await;
        let id = "conv-happy";
        let collection_id =
            setup_conversation(&state, id, "Climate Reports", BASE_SYSTEM_PROMPT).await;

        let events: std::sync::Arc<Mutex<Vec<ChatEvent>>> =
            std::sync::Arc::new(Mutex::new(Vec::new()));
        let sink = events.clone();
        let model = mock_model(MockCompletionModel::from_stream_turns([text_stream_turn(
            "The reports mention rising sea levels.",
        )]));

        send_message_with_model(
            &state,
            &collection_id,
            id,
            "What do the reports say?".into(),
            model,
            move |event| sink.lock().unwrap().push(event),
            CancellationToken::new(),
        )
        .await
        .unwrap();

        // The run ends with its normalized transcript.
        let events = events.lock().unwrap().clone();
        assert!(matches!(
            events.first(),
            Some(ChatEvent::ItemUpserted { item })
                if item.kind == TranscriptKind::UserText && item.provisional
        ));
        assert!(matches!(
            events.last(),
            Some(ChatEvent::RunFinished { items })
                if items.iter().any(|item| item.kind == TranscriptKind::AssistantText)
        ));

        // Memory recorded both sides of the turn.
        let history = load_history(&state, &collection_id, id).await.unwrap();
        assert!(
            history.len() >= 2,
            "expected user + assistant, got {history:?}"
        );
        assert!(matches!(history.first(), Some(Message::User { .. })));
        assert!(matches!(history.last(), Some(Message::Assistant(_))));
    }

    /// The commit event is what the client re-reads the conversation list on:
    /// by then the title from the first user message must be in the list.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_conversation_list_shows_the_new_title_when_the_run_commits() {
        let (_tmp, state) = test_state().await;
        let id = "conv-commit";
        let collection_id =
            setup_conversation(&state, id, "Climate Reports", BASE_SYSTEM_PROMPT).await;

        let at_commit: std::sync::Arc<Mutex<Option<Vec<ConversationSummary>>>> =
            std::sync::Arc::new(Mutex::new(None));
        let observed = at_commit.clone();
        let memory = state.memory.clone();
        let list_collection = collection_id.clone();
        let model = mock_model(MockCompletionModel::from_stream_turns([text_stream_turn(
            "The reports mention rising sea levels.",
        )]));

        send_message_with_model(
            &state,
            &collection_id,
            id,
            "  What do the reports say\nabout the proposed harbor expansion and its costs? ".into(),
            model,
            move |event| {
                if matches!(event, ChatEvent::RunFinished { .. }) {
                    let listed = tokio::task::block_in_place(|| {
                        tokio::runtime::Handle::current()
                            .block_on(memory.list_summaries(&list_collection))
                    });
                    *observed.lock().unwrap() = Some(listed.unwrap());
                }
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();

        let listed = at_commit.lock().unwrap().clone().expect("run committed");
        assert_eq!(listed.len(), 1);
        assert_eq!(
            listed[0].title, "What do the reports say about the proposed harbor expansion…",
            "the title must be durable before the commit event"
        );
    }

    #[tokio::test]
    async fn tool_call_run_commits_the_same_transcript_it_streamed() {
        let (_tmp, state) = test_state().await;
        let id = "conv-tools";
        let collection_id =
            setup_conversation(&state, id, "Climate Reports", BASE_SYSTEM_PROMPT).await;

        let events: std::sync::Arc<Mutex<Vec<ChatEvent>>> =
            std::sync::Arc::new(Mutex::new(Vec::new()));
        let sink = events.clone();
        let model = mock_model(MockCompletionModel::from_stream_turns([
            tool_call_stream_turn(),
            text_stream_turn("Search returned no matches."),
        ]));

        send_message_with_model(
            &state,
            &collection_id,
            id,
            "What do the reports say?".into(),
            model,
            move |event| sink.lock().unwrap().push(event),
            CancellationToken::new(),
        )
        .await
        .unwrap();

        let events = events.lock().unwrap().clone();
        assert!(matches!(
            events.first(),
            Some(ChatEvent::ItemUpserted { item })
                if item.key == "0-0"
                    && item.kind == TranscriptKind::UserText
                    && item.provisional
        ));
        assert!(
            events.iter().any(|event| matches!(
                event,
                ChatEvent::ItemUpserted { item }
                    if item.kind == TranscriptKind::AssistantText && item.streaming
            )),
            "assistant text streams while it receives deltas"
        );

        let run_finished = events
            .iter()
            .rev()
            .find_map(|event| match event {
                ChatEvent::RunFinished { items } => Some(items),
                _ => None,
            })
            .expect("the run finishes with its transcript");

        let history = load_history(&state, &collection_id, id).await.unwrap();
        let stored = from_messages(&history, 0);
        assert_eq!(run_finished, &stored);
        assert!(run_finished.iter().all(|item| !item.provisional));
        assert!(
            run_finished.iter().all(|item| !item.streaming),
            "nothing stays live after the run commits: {run_finished:?}"
        );

        let reasoning = run_finished
            .iter()
            .find(|item| item.kind == TranscriptKind::Reasoning)
            .expect("reasoning item");
        assert_eq!(reasoning.text, "I should search the collection.");
        assert!(events.iter().any(|event| matches!(event, ChatEvent::ItemUpserted { item }
            if item.kind == TranscriptKind::Reasoning && item.streaming && item.text == reasoning.text)));

        let call = run_finished
            .iter()
            .find(|item| item.kind == TranscriptKind::ToolCall)
            .expect("tool call item");
        assert_eq!(call.key, "1-1");
        assert_eq!(call.name, "search_collection");
        assert_eq!(call.text, "{\n  \"query\": \"climate\"\n}");

        let result = run_finished
            .iter()
            .find(|item| item.kind == TranscriptKind::ToolResult)
            .expect("tool result item");
        assert_eq!(result.key, "2-0");
        assert_eq!(result.name, "search_collection");
        assert!(!result.is_error);
        let Some(ToolActivity::Search { hits, coverage, .. }) = result.activity.as_deref() else {
            panic!("expected a search page")
        };
        assert!(hits.is_empty());
        assert_eq!(coverage.evidence, SearchState::Ready);

        let answer = run_finished
            .iter()
            .find(|item| item.kind == TranscriptKind::AssistantText)
            .expect("assistant answer");
        assert_eq!(answer.key, "3-0");
        assert_eq!(answer.text, "Search returned no matches.");
    }

    /// Import a source and wait for its content to be searchable.
    async fn import_searchable(
        state: &AppState,
        namespace: NamespaceId,
        path: std::path::PathBuf,
        contents: &[u8],
        query: &str,
    ) -> String {
        std::fs::write(&path, contents).unwrap();
        state
            .pipeline
            .import_files(namespace, vec![path])
            .await
            .unwrap();
        let document_id = iroh_blobs::Hash::new(contents).to_hex();

        let research = state.research();
        tokio::time::timeout(Duration::from_secs(120), async {
            loop {
                let result = research.search(namespace, query, 0, 10).await.unwrap();
                if result.coverage.evidence == SearchState::Ready
                    && result.hits.iter().any(|hit| hit.document_id == document_id)
                {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the imported document never became searchable");
        document_id
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn repeated_find_matches_have_independent_citations_live_and_reopened() {
        let (temp, state) = test_state().await;
        let id = "conv-matches";
        let collection = setup_conversation(&state, id, "Contracts", BASE_SYSTEM_PROMPT).await;
        let text = format!(
            "First tender approved. {}Last tender cancelled.",
            "Notes. ".repeat(300)
        );
        let document = import_searchable(
            &state,
            collection.parse().unwrap(),
            temp.path().join("minutes.txt"),
            text.as_bytes(),
            "tender",
        )
        .await;
        let model = mock_model(MockCompletionModel::from_stream_turns([
            vec![
                MockStreamEvent::tool_call(
                    "call-1",
                    "find_in_document",
                    serde_json::json!({"document": document, "query": "tender"}),
                ),
                MockStreamEvent::FinalResponse(mock_final(Usage::new())),
            ],
            text_stream_turn(
                r#"[[cite:{"passage":"p0-1","quote":"First tender"}]] and [[cite:{"passage":"p0-2","quote":"Last tender"}]]"#,
            ),
        ]));
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = events.clone();
        send_message_with_model(
            &state,
            &collection,
            id,
            "Which tenders?".into(),
            model,
            move |event| sink.lock().unwrap().push(event),
            CancellationToken::new(),
        )
        .await
        .unwrap();
        let stored = from_messages(&load_history(&state, &collection, id).await.unwrap(), 0);
        let events = events.lock().unwrap();
        let Some(ChatEvent::RunFinished { items }) = events.last() else {
            panic!("expected a completed run")
        };
        assert_eq!(items, &stored);
        let result = stored
            .iter()
            .find(|item| item.kind == TranscriptKind::ToolResult)
            .unwrap();
        let Some(ToolActivity::Find { passages, .. }) = result.activity.as_deref() else {
            panic!("expected text matches")
        };
        assert_eq!(passages.len(), 2);
        let answer = &stored.last().unwrap().answer_citations;
        assert_eq!(answer.len(), 2);
        for (index, (start, _)) in text.match_indices("tender").enumerate() {
            let citation = &passages[index].citation;
            assert!(passages[index]
                .segments
                .iter()
                .any(|segment| segment.highlight && segment.text == "tender"));
            assert_eq!(citation.start_byte, start);
            assert_eq!(citation.end_byte, start + "tender".len());
            assert!(answer[index].verified);
            assert_eq!(answer[index].ranges[0].end_byte, citation.end_byte);
        }
        assert!(events.iter().any(|event| matches!(event, ChatEvent::ItemUpserted { item } if item.streaming && item.answer_citations == *answer)));
    }

    /// The run cites exact words from a search result and links unmatched
    /// wording to its bounded passage. Both links survive reopening.
    #[tokio::test(flavor = "multi_thread")]
    async fn answer_and_tool_citations_restore_from_the_stored_transcript() {
        const TEXT_PDF: &[u8] = include_bytes!("../tests/fixtures/text.pdf");

        let (temp, state) = test_state().await;
        let id = "conv-evidence";
        let collection_id = setup_conversation(&state, id, "Documents", BASE_SYSTEM_PROMPT).await;
        let namespace: NamespaceId = collection_id.parse().unwrap();

        let document_id = import_searchable(
            &state,
            namespace,
            temp.path().join("text.pdf"),
            TEXT_PDF,
            "digital",
        )
        .await;
        let research = state.research();
        let events: std::sync::Arc<Mutex<Vec<ChatEvent>>> =
            std::sync::Arc::new(Mutex::new(Vec::new()));
        let sink = events.clone();
        let model = mock_model(MockCompletionModel::from_stream_turns([
            tool_call_stream_turn_for("digital"),
            vec![
                MockStreamEvent::text("The document describes counting in digital form. ["),
                MockStreamEvent::text(r#"[cite:{"passage":"p0-1","quote":"count as"#),
                MockStreamEvent::text(r#" digital"}]"#),
                MockStreamEvent::text(
                    r#"] It uses this wording [[cite:{"passage":"p0-1","quote":"DIGITAL"}]]."#,
                ),
                MockStreamEvent::text(r#" [[cite:{"passage":"invented","quote":"digital"}]]"#),
                MockStreamEvent::FinalResponse(mock_final(Usage::new())),
            ],
        ]));

        send_message_with_model(
            &state,
            &collection_id,
            id,
            "What does the document say?".into(),
            model,
            move |event| sink.lock().unwrap().push(event),
            CancellationToken::new(),
        )
        .await
        .unwrap();

        let events = events.lock().unwrap().clone();
        let live = events
            .iter()
            .rev()
            .find_map(|event| match event {
                ChatEvent::RunFinished { items } => Some(items.clone()),
                _ => None,
            })
            .expect("the run finishes with its transcript");

        let stored = from_messages(&load_history(&state, &collection_id, id).await.unwrap(), 0);
        assert_eq!(live, stored, "stored and live transcripts agree");

        let result = stored
            .iter()
            .find(|item| item.kind == TranscriptKind::ToolResult)
            .expect("the tool result is in the transcript");
        let Some(ToolActivity::Search { hits, .. }) = result.activity.as_deref() else {
            panic!("expected a search page")
        };
        assert_eq!(hits.len(), 1);
        let citation = &hits[0].passage.citation;
        assert_eq!(citation.document_id, document_id);
        assert_eq!(citation.collection_id, collection_id);
        assert!(hits[0]
            .passage
            .segments
            .iter()
            .any(|segment| segment.highlight && segment.text == "digital"));

        let source = research
            .read(namespace, &document_id, 0, 4_000)
            .await
            .unwrap();
        let source_text = source.text();
        let digital = citation.start_byte;
        assert_eq!(&source_text[digital..citation.end_byte], "digital");

        let answer = stored.last().unwrap();
        assert_eq!(
            answer.text,
            "The document describes counting in digital form. [[insight-citation:0]] It uses this wording [[insight-citation:1]]. "
        );
        assert_eq!(answer.answer_citations.len(), 2);
        let verified = &answer.answer_citations[0];
        assert_eq!(verified.quote, "count as digital");
        assert!(verified.verified);
        assert_eq!(verified.citation.revision, source.citation.revision);
        assert_eq!(verified.citation.document_id, document_id);
        assert_eq!(verified.citation.collection_id, collection_id);
        assert_eq!(
            verified.ranges,
            [CitationRange {
                start_byte: source_text.find("count as digital").unwrap(),
                end_byte: citation.end_byte,
            }]
        );
        let unverified = &answer.answer_citations[1];
        assert_eq!(unverified.quote, "DIGITAL");
        assert!(!unverified.verified);
        assert_eq!(unverified.citation, verified.citation);
        assert_eq!(
            unverified.ranges,
            [CitationRange {
                start_byte: verified.citation.start_byte,
                end_byte: verified.citation.end_byte,
            }]
        );

        let mut streamed = events.iter().filter_map(|event| match event {
            ChatEvent::ItemUpserted { item } if item.kind == TranscriptKind::AssistantText => {
                Some(item)
            }
            _ => None,
        });
        assert!(streamed.clone().any(|item| item.streaming
            && item.text == "The document describes counting in digital form. "));
        assert!(streamed
            .clone()
            .all(|item| !item.text.contains("[[cite:") && !item.text.contains("{\"passage\"")));
        let last = streamed.next_back().unwrap();
        assert_eq!(last.text, answer.text);
        assert_eq!(last.answer_citations, answer.answer_citations);

        // The next turn reads the new main extraction, but earlier evidence
        // remains tied to the extraction that provided it.
        let new_revision = state
            .pipeline
            .reextract_documents(namespace, vec![document_id.clone()], Default::default())
            .await
            .unwrap()
            .unwrap();
        assert_ne!(new_revision, verified.citation.revision);

        // Read a narrower span on the next turn. The same wording can be
        // verified against the earlier search result, but not the new read.
        let base = load_history(&state, &collection_id, id)
            .await
            .unwrap()
            .len();
        let follow_up = format!(
            r#"Earlier [[cite:{{"passage":"p0-1","quote":"count as digital"}}]], and narrowly [[cite:{{"passage":"p{base}-1","quote":"count as digital"}}]]."#
        );
        let model = mock_model(MockCompletionModel::from_stream_turns([
            vec![
                MockStreamEvent::tool_call(
                    "call-2",
                    "read_document",
                    serde_json::json!({
                        "document": document_id,
                        "offset": digital,
                        "max_bytes": 7,
                    }),
                ),
                MockStreamEvent::FinalResponse(mock_final(Usage::new())),
            ],
            text_stream_turn(&follow_up),
        ]));
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = events.clone();
        send_message_with_model(
            &state,
            &collection_id,
            id,
            "Can you narrow that down?".into(),
            model,
            move |event| sink.lock().unwrap().push(event),
            CancellationToken::new(),
        )
        .await
        .unwrap();
        let events = events.lock().unwrap().clone();
        let Some(ChatEvent::RunFinished { items }) = events.last() else {
            panic!("the follow-up should commit");
        };
        let follow_up = items.last().unwrap();
        assert_eq!(
            follow_up.text,
            "Earlier [[insight-citation:0]], and narrowly [[insight-citation:1]]."
        );
        assert_eq!(follow_up.answer_citations[0], *verified);
        let narrow = &follow_up.answer_citations[1];
        assert_eq!(narrow.quote, verified.quote);
        assert!(!narrow.verified);
        assert_eq!(
            narrow.citation,
            crate::research::Citation {
                revision: new_revision,
                ..citation.clone()
            }
        );
        assert_eq!(
            narrow.ranges,
            [CitationRange {
                start_byte: digital,
                end_byte: digital + "digital".len(),
            }]
        );

        // Reopening reconstructs citations from the stored conversation alone.
        let memory = FileConversationMemory::new(state.config.conversations_dir.clone()).unwrap();
        let reopened = from_messages(&memory.load(&collection_id, id).await.unwrap(), 0);
        assert_eq!(reopened, [stored.as_slice(), items.as_slice()].concat());
    }

    #[tokio::test]
    async fn chat_uses_the_saved_system_prompt_without_recording_it_in_history() {
        let (_tmp, state) = test_state().await;
        let id = "conv-saved-prompt";
        let saved_prompt =
            "  Compare the reports by publication date.\nFlag ‘preliminary’ findings.\n";
        let collection_id = setup_conversation(&state, id, "Climate Reports", saved_prompt).await;

        for (question, stored_count) in [("Which report came first?", 2), ("What did it find?", 4)]
        {
            let probe = MockCompletionModel::from_stream_turns([text_stream_turn("An answer.")]);
            send_message_with_model(
                &state,
                &collection_id,
                id,
                question.into(),
                mock_model(probe.clone()),
                |_| {},
                CancellationToken::new(),
            )
            .await
            .unwrap();

            let requests = probe.requests();
            assert_eq!(requests.len(), 1, "model requests for {question:?}");
            let request = &requests[0];
            let system_messages: Vec<_> = request
                .chat_history
                .iter()
                .filter_map(|message| match message.as_ref() {
                    Message::System { content } => Some(content.as_str()),
                    _ => None,
                })
                .collect();
            assert_eq!(
                system_messages,
                [saved_prompt],
                "chat request for {question:?}"
            );

            let history = state.memory.load(&collection_id, id).await.unwrap();
            assert!(
                !history
                    .iter()
                    .any(|message| matches!(message, Message::System { .. })),
                "system prompt leaked into the stored history after {question:?}"
            );
            assert_eq!(
                history.len(),
                stored_count,
                "stored history after {question:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_second_run_continues_the_committed_keys() {
        let (_tmp, state) = test_state().await;
        let id = "conv-second-run";
        let collection_id =
            setup_conversation(&state, id, "Climate Reports", BASE_SYSTEM_PROMPT).await;

        send_message_with_model(
            &state,
            &collection_id,
            id,
            "First question".into(),
            mock_model(MockCompletionModel::from_stream_turns([text_stream_turn(
                "First answer",
            )])),
            |_| {},
            CancellationToken::new(),
        )
        .await
        .unwrap();

        let prior = load_history(&state, &collection_id, id).await.unwrap();
        let prior_items = from_messages(&prior, 0);
        assert_eq!(prior_items.len(), 2);

        let events: std::sync::Arc<Mutex<Vec<ChatEvent>>> =
            std::sync::Arc::new(Mutex::new(Vec::new()));
        let sink = events.clone();
        let model = mock_model(MockCompletionModel::from_stream_turns([
            tool_call_stream_turn(),
            text_stream_turn("Second answer"),
        ]));
        send_message_with_model(
            &state,
            &collection_id,
            id,
            "Second question".into(),
            model,
            move |event| sink.lock().unwrap().push(event),
            CancellationToken::new(),
        )
        .await
        .unwrap();

        let events = events.lock().unwrap().clone();
        let run_finished = events
            .iter()
            .rev()
            .find_map(|event| match event {
                ChatEvent::RunFinished { items } => Some(items.clone()),
                _ => None,
            })
            .expect("the run finishes with its transcript");

        let all = load_history(&state, &collection_id, id).await.unwrap();
        let all_items = from_messages(&all, 0);

        let mut combined = prior_items.clone();
        combined.extend(run_finished.iter().cloned());
        assert_eq!(combined, all_items);
        assert_eq!(&all_items[..prior_items.len()], prior_items.as_slice());
        let listed = state.memory.list_summaries(&collection_id).await.unwrap();
        assert_eq!(listed[0].title, "First question");

        assert!(!run_finished.is_empty());
        assert!(
            run_finished
                .iter()
                .all(|item| prior_items.iter().all(|prior| prior.key != item.key)),
            "the second run must not reuse committed keys"
        );
    }

    #[tokio::test]
    async fn cancelled_before_first_poll_is_deterministic() {
        let (_tmp, state) = test_state().await;
        let id = "conv-cancel";
        let collection_id =
            setup_conversation(&state, id, "Climate Reports", BASE_SYSTEM_PROMPT).await;

        let cancel = CancellationToken::new();
        cancel.cancel();

        let events: std::sync::Arc<Mutex<Vec<ChatEvent>>> =
            std::sync::Arc::new(Mutex::new(Vec::new()));
        let sink = events.clone();
        let model = mock_model(MockCompletionModel::from_stream_turns([text_stream_turn(
            "too late",
        )]));

        send_message_with_model(
            &state,
            &collection_id,
            id,
            "hello".into(),
            model,
            move |event| sink.lock().unwrap().push(event),
            cancel,
        )
        .await
        .unwrap();

        let events = events.lock().unwrap().clone();
        assert!(matches!(
            events.first(),
            Some(ChatEvent::ItemUpserted { item })
                if item.kind == TranscriptKind::UserText
        ));
        assert!(matches!(
            events.last(),
            Some(ChatEvent::RunFinished { items }) if items.is_empty()
        ));
        let history = load_history(&state, &collection_id, id).await.unwrap();
        assert!(history.is_empty(), "cancelled run must not record messages");
    }

    #[tokio::test]
    async fn cancelled_turn_does_not_supply_the_title() {
        let (_tmp, state) = test_state().await;
        let id = "conv-cancelled-title";
        let collection_id =
            setup_conversation(&state, id, "Climate Reports", BASE_SYSTEM_PROMPT).await;

        let cancel = CancellationToken::new();
        let cancel_on_reply = cancel.clone();
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = events.clone();
        let probe = MockCompletionModel::from_stream_turns([
            text_stream_turn("Partial reply"),
            text_stream_turn("Completed reply"),
        ]);

        send_message_with_model(
            &state,
            &collection_id,
            id,
            "Cancelled question".into(),
            mock_model(probe.clone()),
            move |event| {
                if matches!(
                    &event,
                    ChatEvent::ItemUpserted { item }
                        if item.kind == TranscriptKind::AssistantText && !item.text.is_empty()
                ) {
                    cancel_on_reply.cancel();
                }
                sink.lock().unwrap().push(event);
            },
            cancel,
        )
        .await
        .unwrap();

        assert!(matches!(
            events.lock().unwrap().last(),
            Some(ChatEvent::RunFinished { items }) if items.is_empty()
        ));
        let history = state.memory.load(&collection_id, id).await.unwrap();
        assert!(history.is_empty(), "cancelled run must not record messages");
        let listed = state.memory.list_summaries(&collection_id).await.unwrap();
        assert_eq!(listed[0].title, DEFAULT_TITLE);
        assert_eq!(probe.request_count(), 1);

        send_message_with_model(
            &state,
            &collection_id,
            id,
            "First completed question".into(),
            mock_model(probe.clone()),
            |_| {},
            CancellationToken::new(),
        )
        .await
        .unwrap();

        let listed = state.memory.list_summaries(&collection_id).await.unwrap();
        assert_eq!(listed[0].title, "First completed question");
        assert_eq!(probe.request_count(), 2);
    }

    #[tokio::test]
    async fn stream_error_returns_err_without_terminal_event() {
        let (_tmp, state) = test_state().await;
        let id = "conv-stream-error";
        let collection_id =
            setup_conversation(&state, id, "Climate Reports", BASE_SYSTEM_PROMPT).await;

        let events: std::sync::Arc<Mutex<Vec<ChatEvent>>> =
            std::sync::Arc::new(Mutex::new(Vec::new()));
        let sink = events.clone();
        let model = mock_model(MockCompletionModel::from_stream_turns([vec![
            MockStreamEvent::error("provider exploded"),
        ]]));

        let err = send_message_with_model(
            &state,
            &collection_id,
            id,
            "hello".into(),
            model,
            move |event| sink.lock().unwrap().push(event),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();

        assert!(err.to_string().contains("provider exploded"));
        let events = events.lock().unwrap().clone();
        assert!(!events.iter().any(|event| matches!(
            event,
            ChatEvent::RunFinished { .. } | ChatEvent::RunFailed { .. }
        )));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn conversations_keep_the_terms_present_at_creation_even_after_reopening() {
        let (temp, mut state) = test_state().await;
        let collection = setup_conversation(&state, "empty", "Reports", BASE_SYSTEM_PROMPT).await;
        let namespace = collection.parse().unwrap();
        import_searchable(
            &state,
            namespace,
            temp.path().join("first.txt"),
            b"climate",
            "climate",
        )
        .await;

        // The snapshot predates even the first question.
        assert_eq!(
            terms_sent(&state, &collection, "empty").await,
            "The collection has no indexed terms yet."
        );
        create_conversation(&state, namespace, "first", BASE_SYSTEM_PROMPT)
            .await
            .unwrap()
            .unwrap();
        let initial = terms_sent(&state, &collection, "first").await;
        assert!(initial
            .lines()
            .any(|line| line.starts_with("1: ") && line.contains("climate")));
        assert!(!initial.contains("budget"));

        import_searchable(
            &state,
            namespace,
            temp.path().join("second.txt"),
            b"climate budget",
            "budget",
        )
        .await;
        state.memory =
            Arc::new(FileConversationMemory::new(state.config.conversations_dir.clone()).unwrap());
        assert_eq!(terms_sent(&state, &collection, "first").await, initial);

        create_conversation(&state, namespace, "both", BASE_SYSTEM_PROMPT)
            .await
            .unwrap()
            .unwrap();
        let fresh = terms_sent(&state, &collection, "both").await;
        assert!(fresh
            .lines()
            .any(|line| line.starts_with("2: ") && line.contains("climate")));
        assert!(fresh
            .lines()
            .any(|line| line.starts_with("1: ") && line.contains("budget")));
    }

    #[tokio::test]
    async fn run_injects_scope_document_naming_the_collection() {
        let (_tmp, state) = test_state().await;
        let id = "conv-scope";
        let name = "Budget Filings";
        let collection_id = setup_conversation(&state, id, name, BASE_SYSTEM_PROMPT).await;

        let probe = MockCompletionModel::from_stream_turns([text_stream_turn("ok")]);
        let first_probe = probe.clone();
        send_message_with_model(
            &state,
            &collection_id,
            id,
            "summarize".into(),
            mock_model(probe),
            |_| {},
            CancellationToken::new(),
        )
        .await
        .unwrap();

        let scope = first_scope_text(&first_probe);
        assert!(
            scope.contains(name),
            "scope text names the conversation's collection: {scope}"
        );
        assert!(scope.contains("evidence search is ready"));
        assert!(scope.contains("0 active documents only partially indexed"));
        assert!(scope.contains("Counts may be unknown or incomplete"));
    }

    #[tokio::test]
    async fn send_message_runs_in_a_pending_collection_before_its_metadata_arrives() {
        let (_source_tmp, source) = test_state().await;
        let (namespace, _) = source
            .storage
            .create_collection("Pending until first sync")
            .await
            .unwrap();
        let invitation = source.storage.share_collection(namespace).await.unwrap();
        let ticket: iroh_docs::DocTicket = invitation.parse().unwrap();

        let (_tmp, state) = test_state().await;
        let namespace = state.storage.register_collection(&ticket).await.unwrap();
        create_conversation(&state, namespace, "conv-pending", BASE_SYSTEM_PROMPT)
            .await
            .unwrap()
            .unwrap();
        let settings = Settings {
            provider: Some(crate::providers::ProviderSettings {
                family: "ollama/openai".into(),
                model: "llama3".into(),
                api_key: None,
                base_url: None,
            }),
            ..Settings::default()
        };
        settings.save(&state.config.settings_file).unwrap();

        // The run is cancelled before its first poll: reaching it proves the
        // absent metadata was accepted, without a provider call.
        let cancel = CancellationToken::new();
        cancel.cancel();
        send_message(
            &state,
            &namespace.to_string(),
            "conv-pending",
            "hi".into(),
            |_| {},
            cancel,
        )
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn send_message_errors_for_unknown_conversation_and_collection() {
        let (_tmp, state) = test_state().await;
        // A valid collection id that storage does not know.
        let collection_id = iroh_docs::NamespaceSecret::from_bytes(&[7; 32])
            .id()
            .to_string();

        // Missing conversation.
        let err = send_message(
            &state,
            &collection_id,
            "nope",
            "hi".into(),
            |_| {},
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("conversation not found"));

        // A conversation whose collection is gone.
        let id = "conv-orphan";
        state
            .memory
            .create(&collection_id, id, BASE_SYSTEM_PROMPT, None)
            .await
            .unwrap();
        let err = send_message(
            &state,
            &collection_id,
            id,
            "hi".into(),
            |_| {},
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("collection not found"), "{err:#}");
    }

    /// A recorded turn whose tool result carries an image.
    fn tool_result_image_history() -> Vec<Message> {
        let name = ToolName::new("read_document").unwrap();
        let call = "call-1";
        vec![
            Message::user("What does the image show?"),
            Message::Assistant(rig::completion::AssistantMessage::new(vec![
                AssistantContent::tool_call(
                    call,
                    name.clone(),
                    serde_json::json!({"document": "source", "figure": 2}),
                ),
            ])),
            Message::User {
                content: vec![UserContent::ToolResult(ToolResult {
                    call: CallId::from_wire(call),
                    name,
                    content: vec![
                        ToolResultContent::Json {
                            value: serde_json::json!({
                                "figure": { "collection_id": "col", "document_id": "source", "revision": "artifact", "occurrence": 2 },
                                "description": "The image accompanies this result."
                            }),
                        },
                        ToolResultContent::Image(Image {
                            data: DocumentSourceKind::Base64("iVBORw0KGgo=".into()),
                            ..Default::default()
                        }),
                    ],
                    is_error: false,
                })],
            },
            Message::assistant("It shows a chart."),
        ]
    }

    /// How many images a request's messages carry inside tool results.
    fn tool_result_image_count(history: &[std::sync::Arc<Message>]) -> usize {
        history
            .iter()
            .map(|message| match message.as_ref() {
                Message::User { content } => content
                    .iter()
                    .map(|content| match content {
                        UserContent::ToolResult(result) => result
                            .content
                            .iter()
                            .filter(|content| matches!(content, ToolResultContent::Image(_)))
                            .count(),
                        _ => 0,
                    })
                    .sum(),
                _ => 0,
            })
            .sum()
    }

    #[tokio::test]
    async fn agent_passes_recorded_tool_result_images_to_the_completion_model() {
        let (_tmp, state) = test_state().await;
        let id = "conv-image-replay";
        let collection_id =
            setup_conversation(&state, id, "Climate Reports", BASE_SYSTEM_PROMPT).await;
        let store = state.memory.store(&collection_id, id).unwrap();
        let mut log = rig_memory::load_async(&store, id).await.unwrap();
        log.extend(tool_result_image_history());
        rig_memory::save_async(&store, id, &mut log).await.unwrap();

        let probe = MockCompletionModel::from_stream_turns([text_stream_turn("ok")]);
        send_message_with_model(
            &state,
            &collection_id,
            id,
            "Continue".into(),
            mock_model(probe.clone()),
            |_| {},
            CancellationToken::new(),
        )
        .await
        .unwrap();

        let requests = probe.requests();
        assert_eq!(
            tool_result_image_count(&requests[0].chat_history),
            1,
            "the completion model handles replay of the recorded image"
        );
    }

    /// A conversation has at most one registered run. A second start fails
    /// without replacing the first, and the completed run removes only its own
    /// registration so the next run can start.
    #[tokio::test]
    async fn a_conversation_has_one_owned_run_at_a_time() {
        let (_tmp, state) = test_state().await;
        let run: fn(CancellationToken) -> _ = |cancel| async move {
            cancel.cancelled().await;
        };

        state.start_chat_run("conv-owned", run).unwrap();
        let error = state.start_chat_run("conv-owned", run).unwrap_err();
        assert!(
            error.to_string().contains("already has an active chat run"),
            "{error}"
        );

        state
            .cancel_chat_run("conv-owned")
            .expect("the first run is still registered")
            .wait()
            .await;

        state.start_chat_run("conv-owned", run).unwrap();
        state
            .cancel_chat_run("conv-owned")
            .expect("the next run is registered")
            .wait()
            .await;
    }

    /// Cancelling a run through the app's lifecycle leaves no recorded history:
    /// the run's task is joined through the same completion delete and shutdown
    /// wait on.
    #[tokio::test]
    async fn a_cancelled_owned_run_records_no_history() {
        let (_tmp, state) = test_state().await;
        let id = "conv-owned-cancel";
        let collection_id =
            setup_conversation(&state, id, "Climate Reports", BASE_SYSTEM_PROMPT).await;

        let started = Arc::new(Notify::new());
        let proceed = Arc::new(Notify::new());
        let run_started = started.clone();
        let run_proceed = proceed.clone();
        let run_state = state.clone();
        let run_collection = collection_id.clone();
        let run_id = id.to_string();
        state
            .start_chat_run(id, move |cancel| {
                let state = run_state.clone();
                let collection_id = run_collection.clone();
                let id = run_id.clone();
                async move {
                    run_started.notify_one();
                    // Let the test cancel the registration before the agent
                    // starts, so the run observes cancellation before its first
                    // stream poll and cannot win a race with the mock model.
                    run_proceed.notified().await;
                    send_message_with_model(
                        &state,
                        &collection_id,
                        &id,
                        "hello".into(),
                        mock_model(MockCompletionModel::from_stream_turns([text_stream_turn(
                            "too late",
                        )])),
                        |_| {},
                        cancel,
                    )
                    .await
                    .unwrap();
                }
            })
            .unwrap();

        started.notified().await;
        let cancelled = state.cancel_chat_run(id).expect("the run is registered");
        proceed.notify_one();
        cancelled.wait().await;

        let history = load_history(&state, &collection_id, id).await.unwrap();
        assert!(
            history.is_empty(),
            "a cancelled run records nothing: {history:?}"
        );
    }

    /// Shutdown stops admission, cancels a live run and waits for it before
    /// closing the stores. A concurrent shutdown returns only after the one
    /// doing the work has finished, not as soon as it sees the tasks taken.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn concurrent_shutdowns_wait_for_a_cancelled_run_and_close_storage() {
        let (temp, state) = test_state().await;
        let cancelled = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let run_cancelled = cancelled.clone();
        let run_release = release.clone();
        state
            .start_chat_run("conv-stopping", move |cancel| async move {
                cancel.cancelled().await;
                run_cancelled.notify_one();
                run_release.notified().await;
            })
            .unwrap();

        let first_state = state.clone();
        let first = tokio::spawn(async move { first_state.shutdown().await });
        cancelled.notified().await;

        let second_state = state.clone();
        let mut second = tokio::spawn(async move { second_state.shutdown().await });
        assert!(
            tokio::time::timeout(Duration::from_millis(100), &mut second)
                .await
                .is_err(),
            "a concurrent shutdown returned while the run was still active"
        );

        release.notify_one();
        first.await.unwrap().unwrap();
        second.await.unwrap().unwrap();

        let error = state
            .start_chat_run("conv-after-shutdown", |cancel| async move {
                cancel.cancelled().await;
            })
            .unwrap_err();
        assert!(error.to_string().contains("shutting down"), "{error}");

        // Both awaits returned after storage was released: the directory opens
        // again immediately once the shut-down state no longer holds the index.
        let config = state.config.clone();
        drop(state);
        let (reopened, _events) = AppState::new(config).await.unwrap();
        reopened.shutdown().await.unwrap();
        drop(temp);
    }
}
