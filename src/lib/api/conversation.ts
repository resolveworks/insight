import { invoke } from '@tauri-apps/api/core';
import { refreshConversations } from '#lib/invalidation.js';
import type { ConversationSummary, ConversationView } from '#lib/types/chat.js';

// =============================================================================
// Commands
// =============================================================================

/** List a collection's conversations, most recently updated first. */
export function listConversations(
	collectionId: string,
): Promise<ConversationSummary[]> {
	return invoke<ConversationSummary[]>('list_conversations', { collectionId });
}

/** Load a conversation's title and full transcript. */
export function loadConversation(
	collectionId: string,
	conversationId: string,
): Promise<ConversationView> {
	return invoke<ConversationView>('load_conversation', {
		collectionId,
		conversationId,
	});
}

/** Start a chat and return its ID before the conversation list is refreshed. */
export function startChat(collectionId: string): Promise<ConversationView> {
	return invoke<ConversationView>('start_chat', { collectionId });
}

/** Delete a conversation and re-read the collection's conversation list. */
export async function deleteConversation(
	collectionId: string,
	conversationId: string,
): Promise<void> {
	await invoke('delete_conversation', { collectionId, conversationId });
	await refreshConversations(collectionId);
}
