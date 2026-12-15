import { Channel, invoke } from '@tauri-apps/api/core';
import { SvelteMap } from 'svelte/reactivity';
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

let activeCollectionId = $state<string | null>(null);
let selected = $state.raw<Conversation | null>(null);
let pendingSelection: { id: string; done: Promise<void> } | null = null;

// Only running conversations need to be reachable after switching away.
const running = new SvelteMap<string, Conversation>();
const runKey = (collectionId: string, id: string) => `${collectionId}:${id}`;

/** A draft and the same conversation once its first message creates it. */
class Conversation {
	readonly collectionId: string;
	id: string | null;
	items: TranscriptItem[];
	error = $state<string | null>(null);
	#run = $state<{ canCancel: boolean } | null>(null);

	constructor(collectionId: string, view?: ConversationView) {
		this.collectionId = collectionId;
		this.id = $state(view?.id ?? null);
		this.items = $state.raw(view?.transcript ?? []);
	}

	get isGenerating() {
		return this.#run !== null;
	}

	get canCancel() {
		return this.#run?.canCancel ?? false;
	}

	async sendMessage(text: string) {
		const message = text.trim();
		if (!message || this.#run) return;
		this.error = null;
		this.#run = { canCancel: false };
		const run = this.#run;
		const { collectionId } = this;
		const creating = this.id === null;
		if (this.id === null) {
			try {
				const created = await startChat(collectionId);
				this.id = created.id;
				if (selected === this) persistSelection(collectionId, this.id);
			} catch (e) {
				this.error = `Failed to start chat: ${describeError(e)}`;
				this.#run = null;
				return;
			}
		}

		const conversationId = this.id;
		const key = runKey(collectionId, conversationId);
		running.set(key, this);
		// Rust finishes with the committed turn, not the provisional stream.
		const history = this.items;
		const onEvent = new Channel<ChatEvent>((event) => {
			if (event.type === 'item_upserted') {
				const index = this.items.findLastIndex(
					(item) => item.key === event.item.key,
				);
				this.items =
					index === -1
						? [...this.items, event.item]
						: this.items.with(index, event.item);
				return;
			}

			running.delete(key);
			this.#run = null;
			if (event.type === 'run_finished') {
				// Cancellation commits nothing.
				this.items = [...history, ...event.items];
				if (event.items.length) void refreshConversations(collectionId);
			} else {
				this.items = history;
				this.error = event.message;
				if (selected === this) void this.#recover(conversationId);
			}
		});
		try {
			const admission = invoke('send_message', {
				collectionId,
				conversationId,
				message,
				onEvent,
			});
			if (creating) void refreshConversations(collectionId);
			await admission;
			run.canCancel = true;
		} catch (e) {
			running.delete(key);
			this.#run = null;
			this.error = `Failed to send message: ${describeError(e)}`;
		}
	}

	// Rig may have saved messages before Insight failed to record the turn.
	async #recover(id: string) {
		this.#run = { canCancel: false };
		try {
			this.items = (await loadConversation(this.collectionId, id)).transcript;
		} catch {
			// Keep the committed prefix and the original run error.
		} finally {
			this.#run = null;
			void refreshConversations(this.collectionId);
		}
	}

	async cancelGeneration() {
		const run = this.#run;
		if (!run?.canCancel) return;
		run.canCancel = false;
		try {
			// Only the terminal channel event settles the run.
			await invoke('cancel_generation', { conversationId: this.id });
		} catch (e) {
			if (this.#run !== run) return;
			this.error = `Failed to cancel generation: ${describeError(e)}`;
			run.canCancel = true;
		}
	}
}

export type { Conversation };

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

function choose(conversation: Conversation): void {
	pendingSelection = null;
	selected = conversation;
	persistSelection(conversation.collectionId, conversation.id);
}

function chooseDraft(collectionId: string): void {
	choose(new Conversation(collectionId));
}

function openConversation(
	collectionId: string,
	id: string,
	onFailure: (error: unknown) => void | Promise<void>,
): Promise<void> {
	const key = runKey(collectionId, id);
	const live = running.get(key);
	if (live) {
		choose(live);
		return Promise.resolve();
	}
	if (pendingSelection?.id === id) return pendingSelection.done;

	const request = {
		id,
		done: loadConversation(collectionId, id).then(
			(view) => {
				if (pendingSelection === request)
					choose(running.get(key) ?? new Conversation(collectionId, view));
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
		selected ??= new Conversation(collectionId);
		selected.error = `Failed to load conversation: ${describeError(e)}`;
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
			selected ??= new Conversation(collectionId);
			selected.error = `Failed to delete conversation: ${describeError(e)}`;
		}
		return false;
	}

	if (activeCollectionId !== collectionId) return true;
	if (pendingSelection?.id === id) pendingSelection = null;
	if (selected && selected.id !== id) return true;

	selected = null;
	persistSelection(collectionId, null);
	if (!pendingSelection) {
		const next = remainingConversations[0]?.id;
		if (next)
			await openConversation(collectionId, next, () =>
				chooseDraft(collectionId),
			);
		else chooseDraft(collectionId);
	}
	return true;
}

export function getActiveCollectionId(): string | null {
	return activeCollectionId;
}

/** Whether a conversation in the active collection is still running. */
export function isRunning(id: string): boolean {
	return (
		activeCollectionId !== null && running.has(runKey(activeCollectionId, id))
	);
}

export function getSelected(): Conversation | null {
	return selected;
}
