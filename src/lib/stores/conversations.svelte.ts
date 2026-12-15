import { Channel, invoke } from '@tauri-apps/api/core';
import { refreshConversations } from '#lib/invalidation.js';
import {
	deleteConversation as deleteConversationCommand,
	loadConversation,
	startChat,
} from '#lib/api/conversation.js';
import { describeError } from '#lib/api/provider.js';
import type {
	ChatEvent,
	ConversationSummary,
	ConversationView,
	TranscriptItem,
} from '#lib/types/chat.js';

/** A reactive chat, including a draft before its first message creates it. */
export interface Conversation {
	readonly id: string | null;
	readonly items: TranscriptItem[];
	readonly error: string | null;
	readonly isGenerating: boolean;
	readonly canCancel: boolean;
	sendMessage(text: string): Promise<void>;
	cancelGeneration(): Promise<void>;
}

type Session = Conversation & { setError(message: string): void };

let activeCollectionId = $state<string | null>(null);
let selected = $state.raw<Session | null>(null);
let pendingSelection: { id: string; done: Promise<void> } | null = null;

// Only runs outlive their selection. Registry lookups are imperative.
// eslint-disable-next-line svelte/prefer-svelte-reactivity
const running = new Map<string, Session>();
const runKey = (collectionId: string, id: string) => `${collectionId}:${id}`;

function refreshSidebar(collectionId: string): void {
	// A list refresh must not stall or report failure for an admitted send.
	void refreshConversations(collectionId).catch(() => {});
}

function createSession(collectionId: string, view?: ConversationView): Session {
	let id = $state(view?.id ?? null);
	let items = $state.raw<TranscriptItem[]>(view?.transcript ?? []);
	let error = $state<string | null>(null);
	let isGenerating = $state(false);
	let canCancel = $state(false);
	let currentChannel: Channel<ChatEvent> | null = null;

	async function reconcileFailure(conversationId: string): Promise<void> {
		try {
			// Rust may have saved messages before failing to record the turn.
			items = (await loadConversation(collectionId, conversationId)).transcript;
		} catch {
			// Keep the committed prefix and the original run error.
		} finally {
			isGenerating = false;
			refreshSidebar(collectionId);
		}
	}

	const conversation: Session = {
		get id() {
			return id;
		},
		get items() {
			return items;
		},
		get error() {
			return error;
		},
		get isGenerating() {
			return isGenerating;
		},
		get canCancel() {
			return canCancel;
		},
		setError(message) {
			error = message;
		},
		async sendMessage(text) {
			const message = text.trim();
			if (!message || isGenerating) return;
			isGenerating = true;
			error = null;

			const creating = id === null;
			if (id === null) {
				try {
					const created = await startChat(collectionId);
					id = created.id;
					items = created.transcript;
					if (selected === conversation) persistSelection(collectionId, id);
				} catch (e) {
					error = `Failed to start chat: ${describeError(e)}`;
					isGenerating = false;
					return;
				}
			}

			const conversationId = id;
			const key = runKey(collectionId, conversationId);
			function releaseRun() {
				currentChannel = null;
				canCancel = false;
				running.delete(key);
			}

			const channel = new Channel<ChatEvent>((event) => {
				if (currentChannel !== channel) return;
				if (event.type === 'item_upserted') {
					const index = items.findIndex((item) => item.key === event.item.key);
					items =
						index === -1
							? [...items, event.item]
							: items.with(index, event.item);
					return;
				}

				releaseRun();
				items = items.filter((item) => !item.provisional);
				if (event.type === 'run_finished') {
					// A cancelled run has no committed suffix.
					items = [...items, ...event.items];
					if (event.items.length) refreshSidebar(collectionId);
				} else if (selected === conversation) {
					error = event.message;
					void reconcileFailure(conversationId);
					return;
				}
				isGenerating = false;
			});
			currentChannel = channel;
			running.set(key, conversation);

			try {
				const admission = invoke('send_message', {
					collectionId,
					conversationId,
					message,
					onEvent: channel,
				});
				if (creating) refreshSidebar(collectionId);
				await admission;
				if (currentChannel === channel) canCancel = true;
			} catch (e) {
				if (currentChannel !== channel) return;
				releaseRun();
				error = `Failed to send message: ${describeError(e)}`;
				isGenerating = false;
			}
		},
		async cancelGeneration() {
			const channel = currentChannel;
			if (!canCancel || !id || !channel) return;
			canCancel = false;
			try {
				await invoke('cancel_generation', { conversationId: id });
				// The channel's terminal event, not this acknowledgement, settles the run.
			} catch (e) {
				if (currentChannel !== channel) return;
				error = `Failed to cancel generation: ${describeError(e)}`;
				canCancel = true;
			}
		},
	};
	return conversation;
}

const storageKey = (collectionId: string) =>
	`insight:activeConversationId:${collectionId}`;

function readStoredId(collectionId: string): string | null {
	try {
		return localStorage.getItem(storageKey(collectionId));
	} catch {
		return null;
	}
}

function persistSelection(collectionId: string, id: string | null): void {
	try {
		if (id) localStorage.setItem(storageKey(collectionId), id);
		else localStorage.removeItem(storageKey(collectionId));
	} catch {
		// Storage may be unavailable.
	}
}

function choose(collectionId: string, conversation: Session): void {
	pendingSelection = null;
	selected = conversation;
	persistSelection(collectionId, conversation.id);
}

function chooseDraft(collectionId: string): void {
	choose(collectionId, createSession(collectionId));
}

function openConversation(
	collectionId: string,
	id: string,
	onFailure: (error: unknown) => void | Promise<void>,
): Promise<void> {
	const key = runKey(collectionId, id);
	const session = running.get(key);
	if (session) {
		choose(collectionId, session);
		return Promise.resolve();
	}
	if (pendingSelection?.id === id) return pendingSelection.done;

	const request = {
		id,
		done: loadConversation(collectionId, id).then(
			(view) => {
				if (pendingSelection === request)
					choose(
						collectionId,
						running.get(key) ?? createSession(collectionId, view),
					);
			},
			(e) => {
				if (pendingSelection !== request) return;
				pendingSelection = null;
				return onFailure(e);
			},
		),
	};
	pendingSelection = request;
	return request.done;
}

/** Open a collection's remembered chat, most recent chat, or a fresh draft. */
export async function initialize(
	collectionId: string,
	conversations: ConversationSummary[],
): Promise<void> {
	if (activeCollectionId === collectionId) {
		await pendingSelection?.done;
		return;
	}
	activeCollectionId = collectionId;
	pendingSelection = null;
	selected = null;

	const draft = () => chooseDraft(collectionId);
	const recent = conversations[0]?.id;
	const openRecent = () =>
		recent ? openConversation(collectionId, recent, draft) : draft();
	const stored = readStoredId(collectionId);
	if (
		stored &&
		stored !== recent &&
		conversations.some((c) => c.id === stored)
	) {
		await openConversation(collectionId, stored, openRecent);
	} else {
		await openRecent();
	}
}

/** Select from history, reusing a running chat without loading its transcript. */
export async function selectConversation(id: string): Promise<void> {
	const collectionId = activeCollectionId;
	if (!collectionId)
		throw new Error('Cannot select a chat without a collection');
	if (selected?.id === id) {
		pendingSelection = null;
		return;
	}
	await openConversation(collectionId, id, (e) => {
		selected ??= createSession(collectionId);
		selected.setError(`Failed to load conversation: ${describeError(e)}`);
	});
}

/** Select a new draft without persisting it or interrupting the previous chat. */
export function newConversation(): void {
	if (!activeCollectionId)
		throw new Error('Cannot start a chat without a collection');
	chooseDraft(activeCollectionId);
}

/** Delete a chat, choosing the most recent remaining chat if needed. */
export async function deleteConversation(
	id: string,
	remainingConversations: ConversationSummary[],
): Promise<boolean> {
	const collectionId = activeCollectionId;
	if (!collectionId) return false;
	const previous = selected;

	try {
		await deleteConversationCommand(collectionId, id);
	} catch (e) {
		if (activeCollectionId === collectionId && selected === previous) {
			selected ??= createSession(collectionId);
			selected.setError(`Failed to delete conversation: ${describeError(e)}`);
		}
		return false;
	}

	if (activeCollectionId === collectionId) {
		const deletingPending = pendingSelection?.id === id;
		if (deletingPending) pendingSelection = null;
		if (selected?.id === id || (deletingPending && !selected)) {
			selected = null;
			persistSelection(collectionId, null);
			const next = remainingConversations[0]?.id;
			if (!pendingSelection) {
				if (next)
					await openConversation(collectionId, next, () =>
						chooseDraft(collectionId),
					);
				else chooseDraft(collectionId);
			}
		}
	}
	return true;
}

export function getActiveCollectionId(): string | null {
	return activeCollectionId;
}

export function getActiveId(): string | null {
	return selected?.id ?? null;
}

export function getSelected(): Conversation | null {
	return selected;
}
