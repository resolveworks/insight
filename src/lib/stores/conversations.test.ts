import { beforeEach, describe, expect, it, vi } from 'vitest';
import { mockIPC } from '@tauri-apps/api/mocks';
import type { Channel } from '@tauri-apps/api/core';
import type {
	ChatEvent,
	ConversationView,
	TranscriptItem,
} from '#lib/types/chat.js';

const summary = (id: string) => ({ id, title: `Chat ${id}` });

function view(
	collectionId: string,
	id: string,
	transcript: TranscriptItem[] = [],
): ConversationView {
	return { ...summary(id), collection_id: collectionId, transcript };
}

function item(
	key: string,
	text: string,
	fields: Partial<TranscriptItem> = {},
): TranscriptItem {
	return {
		key,
		text,
		kind: 'assistant_text',
		name: '',
		provisional: false,
		streaming: false,
		is_error: false,
		activity: null,
		answer_citations: [],
		...fields,
	};
}

const upsert = (value: TranscriptItem): ChatEvent => ({
	type: 'item_upserted',
	item: value,
});
const finish = (items: TranscriptItem[]): ChatEvent => ({
	type: 'run_finished',
	items,
});
const fail = (message: string): ChatEvent => ({ type: 'run_failed', message });

function mockBackend() {
	type ChatArgs = { collectionId: string; conversationId: string };
	type SendArgs = ChatArgs & { message: string; onEvent: Channel<ChatEvent> };
	const load = vi.fn<
		(args: ChatArgs) => ConversationView | Promise<ConversationView>
	>(({ collectionId, conversationId }) => view(collectionId, conversationId));
	const start = vi.fn<
		(args: {
			collectionId: string;
		}) => ConversationView | Promise<ConversationView>
	>(({ collectionId }) => view(collectionId, 'new-chat'));
	const send = vi.fn<(args: SendArgs) => void | Promise<void>>();
	const cancel = vi.fn<(args: { conversationId: string }) => void>();
	const remove = vi.fn<(args: ChatArgs) => void | Promise<void>>();
	mockIPC((command, args) => {
		switch (command) {
			case 'load_conversation':
				return load(args as ChatArgs);
			case 'start_chat':
				return start(args as { collectionId: string });
			case 'send_message':
				return send(args as SendArgs);
			case 'cancel_generation':
				return cancel(args as { conversationId: string });
			case 'delete_conversation':
				return remove(args as ChatArgs);
			default:
				throw new Error(`Unexpected command: ${command}`);
		}
	});

	function channelFor(conversationId: string) {
		const request = send.mock.calls.findLast(
			([args]) => args.conversationId === conversationId,
		)?.[0];
		if (!request) throw new Error(`No send for ${conversationId}`);
		return request.onEvent;
	}

	return { load, start, send, cancel, remove, channelFor };
}

async function importStore() {
	const store = await import('./conversations.svelte');
	const { invalidate } = await import('$app/navigation');
	return { ...store, invalidate: vi.mocked(invalidate) };
}

const remembered = (collectionId: string) =>
	`insight:activeConversationId:${collectionId}`;

describe('conversation ownership', () => {
	beforeEach(() => {
		vi.resetModules();
		localStorage.clear();
	});

	it('keeps independent live transcripts across collections and reloads only when reopening an idle chat', async () => {
		const backend = mockBackend();
		const history = [item('0-0', 'Previous answer')];
		let savedA = history;
		backend.load.mockImplementation(({ collectionId, conversationId }) =>
			view(collectionId, conversationId, conversationId === 'a' ? savedA : []),
		);
		const store = await importStore();
		await store.initialize('col1', [summary('a')]);
		const a = store.getSelected()!;
		const committed = a.history;
		expect(committed).toEqual(history);
		await a.sendMessage('Question A');
		const aChannel = backend.channelFor('a');
		aChannel.onmessage(upsert(item('1-0', 'Searching', { provisional: true })));

		await store.initialize('col2', [summary('b')]);
		const b = store.getSelected()!;
		await b.sendMessage('Question B');
		const bChannel = backend.channelFor('b');
		const bPartial = item('0-0', 'Reply B…', {
			provisional: true,
			streaming: true,
		});
		bChannel.onmessage(upsert(bPartial));
		const aPartial = item('1-0', 'Searching papers…', { provisional: true });
		aChannel.onmessage(upsert(aPartial));
		expect(store.getSelected()?.live).toEqual([bPartial]);

		await store.initialize('col1', [summary('a')]);
		expect(store.getSelected()).toBe(a);
		expect(a.history).toBe(committed);
		expect(a.live).toEqual([aPartial]);
		expect(a.isGenerating).toBe(true);
		await store.initialize('col2', [summary('b')]);
		expect(store.getSelected()).toBe(b);
		expect(backend.load).toHaveBeenCalledTimes(2);
		expect(backend.cancel).not.toHaveBeenCalled();

		const aTurn = item('1-0', '', {
			kind: 'tool_result',
			name: 'read_document',
			activity: {
				kind: 'read',
				passage: {
					citation: {
						collection_id: 'col1',
						file_id: 'doc',
						file_name: 'report.pdf',
						revision: 'rev',
						start_byte: 0,
						end_byte: 8,
					},
					segments: [{ text: 'A paper.', highlight: false }],
				},
			},
		});
		savedA = [...history, aTurn];
		aChannel.onmessage(finish([aTurn]));
		expect(a.history).toEqual(savedA);
		expect(a.live).toEqual([]);
		expect(store.getSelected()).toBe(b);
		expect(b.live).toEqual([bPartial]);
		expect(b.isGenerating).toBe(true);
		expect(store.invalidate).toHaveBeenCalledWith(
			'app:conversations:col1',
			true,
		);

		const bTurn = item('0-0', 'Reply B.');
		bChannel.onmessage(finish([bTurn]));
		expect(b.history).toEqual([bTurn]);
		expect(b.isGenerating).toBe(false);
		expect(b.canCancel).toBe(false);
		expect(store.invalidate).toHaveBeenCalledWith(
			'app:conversations:col2',
			true,
		);
		expect(backend.load).toHaveBeenCalledTimes(2);

		await store.initialize('col1', [summary('a')]);
		expect(store.getSelected()).not.toBe(a);
		expect(store.getSelected()?.history).toEqual(savedA);
		expect(backend.load).toHaveBeenCalledTimes(3);
	});

	it('waits for admission before cancelling, and for the terminal event before ending the run', async () => {
		const backend = mockBackend();
		const admitted = Promise.withResolvers<void>();
		backend.send.mockReturnValueOnce(admitted.promise);
		const history = [item('0-0', 'Previous answer')];
		backend.load.mockReturnValueOnce(view('col1', 'a', history));
		const store = await importStore();
		await store.initialize('col1', [summary('a')]);
		const a = store.getSelected()!;
		const sent = a.sendMessage('Question');
		expect(a).toMatchObject({ isGenerating: true, canCancel: false });
		await a.cancelGeneration();
		expect(backend.cancel).not.toHaveBeenCalled();

		admitted.resolve();
		await sent;
		expect(a.canCancel).toBe(true);
		const partial = item('1-0', 'Partial answer', { provisional: true });
		const channel = backend.channelFor('a');
		channel.onmessage(upsert(partial));
		await a.cancelGeneration();
		expect(backend.cancel).toHaveBeenCalledExactlyOnceWith({
			conversationId: 'a',
		});
		expect(a).toMatchObject({
			isGenerating: true,
			canCancel: false,
			history,
			live: [partial],
		});
		await a.sendMessage('Too soon');
		expect(backend.send).toHaveBeenCalledTimes(1);

		store.newConversation();
		await store.selectConversation('a');
		expect(store.getSelected()).toBe(a);
		channel.onmessage(finish([]));
		expect(a).toMatchObject({
			isGenerating: false,
			canCancel: false,
			history,
			live: [],
		});
		expect(backend.load).toHaveBeenCalledTimes(1);
	});

	it('retracts only the failed attempt’s live items and keeps accepting the retry', async () => {
		const backend = mockBackend();
		const history = [item('0-0', 'Previous answer')];
		backend.load.mockReturnValueOnce(view('col1', 'a', history));
		const store = await importStore();
		await store.initialize('col1', [summary('a')]);
		const conversation = store.getSelected()!;
		await conversation.sendMessage('Question');
		const channel = backend.channelFor('a');
		const question = item('1-0', 'Question', {
			kind: 'user_text',
			provisional: true,
		});
		const reasoning = item('2-0', 'First attempt', {
			kind: 'reasoning',
			provisional: true,
		});
		const partial = item('2-1', 'Discarded answer', { provisional: true });
		for (const part of [question, reasoning, partial])
			channel.onmessage(upsert(part));
		channel.onmessage({
			type: 'items_removed',
			keys: [reasoning.key, partial.key],
		});
		expect(conversation).toMatchObject({
			history,
			live: [question],
			isGenerating: true,
			canCancel: true,
			error: null,
		});
		expect(store.isRunning('a')).toBe(true);

		const answer = item(partial.key, 'Retried answer');
		const retried = { ...answer, provisional: true };
		channel.onmessage(upsert(retried));
		expect(conversation.live).toEqual([question, retried]);
		const committed = [{ ...question, provisional: false }, answer];
		channel.onmessage(finish(committed));
		expect(conversation).toMatchObject({
			history: [...history, ...committed],
			live: [],
			isGenerating: false,
			error: null,
		});
	});

	it('returns an unsuccessful question to the composer when recovery finds no saved turn', async () => {
		const backend = mockBackend();
		const store = await importStore();
		await store.initialize('col1', [summary('a')]);
		const conversation = store.getSelected()!;
		await conversation.sendMessage('Which contracts?');
		backend.channelFor('a').onmessage(fail('Provider unavailable'));
		await vi.waitFor(() => expect(conversation.draft).toBe('Which contracts?'));
	});

	it('reconciles persisted messages on a displayed channel failure before allowing another send', async () => {
		const backend = mockBackend();
		const readback = Promise.withResolvers<ConversationView>();
		const store = await importStore();
		await store.initialize('col1', [summary('a')]);
		const a = store.getSelected()!;
		await a.sendMessage('Question');
		const channel = backend.channelFor('a');
		channel.onmessage(
			upsert(item('0-0', 'Partial answer', { provisional: true })),
		);
		backend.load.mockReturnValueOnce(readback.promise);
		channel.onmessage(fail('Could not update the title'));
		expect(a).toMatchObject({
			error: 'Could not update the title',
			history: [],
			live: [],
			canCancel: false,
		});
		await a.sendMessage('Too soon');
		expect(backend.send).toHaveBeenCalledTimes(1);

		const saved = [item('0-0', 'Saved answer')];
		readback.resolve(view('col1', 'a', saved));
		await vi.waitFor(() => expect(a.isGenerating).toBe(false));
		expect(a.history).toEqual(saved);
		expect(a.draft).toBe('');
		expect(a.error).toBe('Could not update the title');
		expect(backend.load).toHaveBeenCalledTimes(2);
		expect(store.invalidate).toHaveBeenCalledWith(
			'app:conversations:col1',
			true,
		);
		await a.sendMessage('Next question');
		expect(a.error).toBeNull();
		backend.channelFor('a').onmessage(finish([item('1-0', 'Next answer')]));
	});

	it('does not reload or surface a background failure', async () => {
		const backend = mockBackend();
		const store = await importStore();
		await store.initialize('col1', [summary('a')]);
		const a = store.getSelected()!;
		await a.sendMessage('Question');
		await store.selectConversation('b');
		const b = store.getSelected()!;
		backend.channelFor('a').onmessage(fail('Provider failed'));
		expect(backend.load).toHaveBeenCalledTimes(2);
		expect(store.getSelected()).toBe(b);
		expect(b.error).toBeNull();
		const saved = [item('0-0', 'Saved answer')];
		backend.load.mockReturnValueOnce(view('col1', 'a', saved));
		await store.selectConversation('a');
		expect(store.getSelected()).not.toBe(a);
		expect(store.getSelected()).toMatchObject({ error: null, history: saved });
	});

	it('starts a draft in its own collection without taking over a newer selection or waiting for the sidebar', async () => {
		const backend = mockBackend();
		const creation = Promise.withResolvers<ConversationView>();
		backend.start.mockReturnValueOnce(creation.promise);
		const store = await importStore();
		const refresh = Promise.withResolvers<void>();
		store.invalidate.mockReturnValueOnce(refresh.promise);
		await store.initialize('col1', []);
		const draft = store.getSelected()!;
		const sent = draft.sendMessage(' Question ');
		expect(draft).toMatchObject({
			id: null,
			isGenerating: true,
			canCancel: false,
		});
		await draft.sendMessage('Duplicate');
		expect(backend.start).toHaveBeenCalledExactlyOnceWith({
			collectionId: 'col1',
		});

		// Select another chat in col1, then leave for a different collection.
		await store.selectConversation('a');
		await store.initialize('col2', [summary('b')]);
		const b = store.getSelected();
		creation.resolve(view('col1', 'new-chat'));
		await sent;
		expect(store.getSelected()).toBe(b);
		expect(store.getSelected()?.id).toBe('b');
		expect(localStorage.getItem(remembered('col1'))).toBe('a');
		expect(backend.send).toHaveBeenCalledExactlyOnceWith(
			expect.objectContaining({
				collectionId: 'col1',
				conversationId: 'new-chat',
				message: 'Question',
			}),
		);
		expect(store.invalidate).toHaveBeenCalledWith(
			'app:conversations:col1',
			true,
		);
		expect(draft.id).toBe('new-chat');

		await store.initialize('col1', [summary('new-chat'), summary('a')]);
		expect(store.getSelected()?.id).toBe('a');
		await store.selectConversation('new-chat');
		expect(store.getSelected()).toBe(draft);
		expect(backend.load).not.toHaveBeenCalledWith({
			collectionId: 'col1',
			conversationId: 'new-chat',
		});
		backend
			.channelFor('new-chat')
			.onmessage(finish([item('0-0', 'First answer')]));
		refresh.resolve();
	});

	it('reports creation and admission errors on the same draft object', async () => {
		const backend = mockBackend();
		backend.start.mockImplementationOnce(() => {
			throw { message: 'Disk is read-only' };
		});
		backend.send.mockImplementationOnce(() => {
			throw { message: 'Conversation already has an active chat run' };
		});
		const store = await importStore();
		await store.initialize('col1', []);
		const draft = store.getSelected()!;
		await draft.sendMessage('Question');
		expect(draft).toMatchObject({
			id: null,
			error: 'Failed to start chat: Disk is read-only',
			isGenerating: false,
			canCancel: false,
		});
		await draft.sendMessage('Try again');
		expect(store.getSelected()).toBe(draft);
		expect(store.getSelected()?.id).toBe('new-chat');
		expect(localStorage.getItem(remembered('col1'))).toBe('new-chat');
		expect(draft).toMatchObject({
			error:
				'Failed to send message: Conversation already has an active chat run',
			isGenerating: false,
			canCancel: false,
		});
		expect(backend.load).not.toHaveBeenCalled();
	});

	it('ignores a superseded initial read when returning to the same collection', async () => {
		const backend = mockBackend();
		const stale = Promise.withResolvers<ConversationView>();
		backend.load.mockReturnValueOnce(stale.promise);
		const store = await importStore();
		expect(store.getSelected()).toBeNull();
		const first = store.initialize('col1', [summary('old')]);
		await store.initialize('col2', [summary('b')]);
		expect(store.getSelected()?.id).toBe('b');
		await store.initialize('col1', [summary('new')]);
		stale.resolve(view('col1', 'old'));
		await first;
		expect(store.getActiveCollectionId()).toBe('col1');
		expect(store.getSelected()?.id).toBe('new');
		expect(localStorage.getItem(remembered('col1'))).toBe('new');
	});

	it('does not let late history loads or errors replace a newer selection or draft', async () => {
		const backend = mockBackend();
		const slow = Promise.withResolvers<ConversationView>();
		const missing = Promise.withResolvers<ConversationView>();
		const store = await importStore();
		await store.initialize('col1', [summary('a')]);
		backend.load.mockReturnValueOnce(slow.promise);
		const opening = store.selectConversation('slow');
		await store.selectConversation('b');
		slow.resolve(view('col1', 'slow'));
		await opening;
		expect(store.getSelected()?.id).toBe('b');

		backend.load.mockReturnValueOnce(missing.promise);
		const failing = store.selectConversation('missing');
		store.newConversation();
		const draft = store.getSelected();
		missing.reject({ message: 'Conversation not found' });
		await failing;
		expect(store.getSelected()).toBe(draft);
		expect(draft).toMatchObject({ id: null, history: [], error: null });
		expect(localStorage.getItem(remembered('col1'))).toBeNull();
		expect(backend.start).not.toHaveBeenCalled();
	});

	it('restores a remembered chat, silently falls back to the most recent, and reports a manual load failure', async () => {
		const backend = mockBackend();
		localStorage.setItem(remembered('col1'), 'older');
		localStorage.setItem(remembered('col2'), 'missing');
		backend.load.mockImplementation(({ collectionId, conversationId }) => {
			if (conversationId === 'missing')
				throw { message: 'Conversation not found' };
			return view(collectionId, conversationId);
		});
		const store = await importStore();
		await store.initialize('col1', [summary('recent'), summary('older')]);
		expect(store.getSelected()?.id).toBe('older');
		await store.initialize('col2', [summary('b'), summary('missing')]);
		expect(store.getSelected()).toMatchObject({ id: 'b', error: null });
		const b = store.getSelected();
		await store.initialize('col2', [summary('different')]);
		expect(store.getSelected()).toBe(b);
		await store.selectConversation('missing');
		expect(store.getSelected()).toBe(b);
		expect(b?.error).toBe(
			'Failed to load conversation: Conversation not found',
		);
	});

	it('isolates unfinished questions by collection and forgets them on removal', async () => {
		mockIPC((cmd) => {
			if (cmd === 'load_conversation') return view('col1', 'a');
		});
		const store = await importStore();
		const { removeCollection } = await import('#lib/api/collection.js');
		await store.initialize('col1', [summary('a')]);
		store.newConversation();
		store.getSelected()!.draft = 'First collection';
		await store.initialize('col2', []);
		expect(store.getSelected()?.draft).toBe('');
		store.getSelected()!.draft = 'Second collection';
		await store.initialize('col1', [summary('a')]);
		expect(store.getSelected()?.draft).toBe('First collection');
		await removeCollection('col1');
		await store.initialize('col1', []);
		expect(store.getSelected()?.draft).toBe('');
		await store.initialize('col2', []);
		expect(store.getSelected()?.draft).toBe('Second collection');
	});

	it('preserves the selection on a failed delete and opens a draft after deleting the last chat', async () => {
		const backend = mockBackend();
		backend.remove.mockImplementationOnce(() => {
			throw { message: 'Disk is read-only' };
		});
		const store = await importStore();
		await store.initialize('col1', [summary('a')]);
		store.getSelected()!.draft = 'Follow up';
		expect(await store.deleteConversation('a', [])).toBe(false);
		expect(store.getSelected()).toMatchObject({
			id: 'a',
			error: 'Failed to delete conversation: Disk is read-only',
			draft: 'Follow up',
		});
		expect(await store.deleteConversation('a', [])).toBe(true);
		expect(backend.remove).toHaveBeenLastCalledWith({
			collectionId: 'col1',
			conversationId: 'a',
		});
		expect(store.getSelected()).toMatchObject({
			id: null,
			history: [],
			error: null,
		});
		expect(store.invalidate).toHaveBeenCalledWith(
			'app:conversations:col1',
			true,
		);
		expect(backend.start).not.toHaveBeenCalled();
	});

	it('does not redirect to the remaining chat when the user has already switched collections', async () => {
		const backend = mockBackend();
		const deletion = Promise.withResolvers<void>();
		backend.remove.mockReturnValueOnce(deletion.promise);
		const store = await importStore();
		await store.initialize('col1', [summary('a'), summary('other')]);
		const removing = store.deleteConversation('a', [summary('other')]);
		await store.initialize('col2', [summary('b')]);
		deletion.resolve();
		expect(await removing).toBe(true);
		expect(store.getActiveCollectionId()).toBe('col2');
		expect(store.getSelected()?.id).toBe('b');
		expect(store.invalidate).toHaveBeenCalledWith(
			'app:conversations:col1',
			true,
		);
	});
});
