import { describe, it, expect, afterEach, beforeEach } from 'vitest';
import {
	render,
	screen,
	cleanup,
	fireEvent,
	waitFor,
} from '@testing-library/svelte';
import { mockIPC } from '@tauri-apps/api/mocks';
import { page } from '$app/state';
import Chat from './Chat.svelte';
import * as chat from '#lib/stores/conversations.svelte.js';
import type {
	Citation,
	ConversationSummary,
	PassageRef,
	TranscriptItem,
	TranscriptKind,
} from '#lib/types/chat.js';

/** jsdom lays out nothing: give the transcript a viewport shorter than its content. */
function scrollableTranscript(transcript: HTMLElement) {
	Object.defineProperty(transcript, 'clientHeight', { value: 400 });
	Object.defineProperty(transcript, 'scrollHeight', { value: 2000 });
}

const collection = {
	id: 'col1',
	name: 'Climate Research',
	document_count: 2,
};

const props = {
	collection,
	providerReady: true,
	searchReady: true,
};

type RenderOptions = {
	conversations?: ConversationSummary[];
	transcript?: TranscriptItem[];
};

function item(
	key: string,
	kind: TranscriptKind,
	fields: Partial<TranscriptItem> = {},
): TranscriptItem {
	return {
		key,
		kind,
		name: '',
		text: '',
		provisional: false,
		is_error: false,
		streaming: false,
		evidence: [],
		answer_citations: [],
		...fields,
	};
}

/** One typed evidence reference, as the backend attaches to a tool result. */
function evidenceRef(
	citation: Partial<Citation> = {},
	quote?: string,
): PassageRef {
	return {
		citation: {
			collection_id: 'col1',
			document_id: 'doc-1',
			document_name: 'report.pdf',
			revision: 'rev-1',
			start_byte: 100,
			end_byte: 120,
			...citation,
		},
		...(quote === undefined ? {} : { quote }),
	};
}

const userItem = (text: string) => item('0-0', 'user_text', { text });

const toolCall = (key: string, name: string, args: unknown): TranscriptItem =>
	item(key, 'tool_call', {
		name,
		text: JSON.stringify(args, null, 2),
	});

const toolResult = (
	key: string,
	name: string,
	result: unknown,
	fields: Partial<TranscriptItem> = {},
): TranscriptItem =>
	item(key, 'tool_result', {
		name,
		text: typeof result === 'string' ? result : JSON.stringify(result),
		...fields,
	});

beforeEach(() => {
	localStorage.clear();
});

afterEach(() => {
	cleanup();
});

async function renderChat(
	collectionId: string,
	overrides: Partial<typeof props> = {},
	opts: RenderOptions = {},
) {
	mockIPC((cmd) => {
		if (cmd === 'load_conversation') {
			return {
				id: 'c1',
				collection_id: collectionId,
				title: 'Existing chat',
				transcript: opts.transcript ?? [],
			};
		}
		if (cmd === 'list_providers') return [];
	});

	await chat.initialize(collectionId, opts.conversations ?? []);
	page.data = {
		provider: {
			current: null,
			status: { family: null, model: null, error: null },
		},
	};
	render(Chat, { props: { ...props, ...overrides } });
}

describe('Chat', () => {
	it('invites questions when the collection is ready for search', async () => {
		await renderChat('empty-state');

		expect(
			screen.getByText('Ask questions about Climate Research'),
		).toBeInTheDocument();
		expect(
			screen.getByPlaceholderText('Ask about your documents...'),
		).toBeEnabled();
	});

	it('does not invite questions just because the collection has documents', async () => {
		await renderChat('not-indexed', { searchReady: false });

		expect(screen.getByText('No searchable documents yet')).toBeInTheDocument();
		expect(
			screen.getByPlaceholderText('No documents available for search'),
		).toBeDisabled();
		expect(screen.getByRole('button', { name: 'Send' })).toBeDisabled();
	});

	it('directs an empty collection to Documents instead of inviting questions', async () => {
		await renderChat('no-docs', {
			collection: { ...collection, document_count: 0 },
			searchReady: false,
		});

		expect(
			screen.getByText('No documents in Climate Research'),
		).toBeInTheDocument();
		expect(
			screen.queryByText('Ask questions about Climate Research'),
		).not.toBeInTheDocument();
		const link = screen.getByRole('link', { name: 'Go to Documents' });
		expect(link).toHaveAttribute('href', '/collections/col1/documents');
		expect(
			screen.getByPlaceholderText('Add documents to start asking questions'),
		).toBeDisabled();
		expect(screen.getByRole('button', { name: 'Send' })).toBeDisabled();
	});

	it('keeps a stored transcript and disables the composer in an empty collection', async () => {
		await renderChat(
			'no-docs-with-history',
			{ collection: { ...collection, document_count: 0 }, searchReady: false },
			{
				conversations: [{ id: 'c1', title: 'Existing chat' }],
				transcript: [userItem('Earlier question')],
			},
		);

		expect(await screen.findByText('Earlier question')).toBeInTheDocument();
		expect(
			screen.queryByText('No documents in Climate Research'),
		).not.toBeInTheDocument();
		expect(screen.getByRole('button', { name: 'Send' })).toBeDisabled();
	});

	it('shows a stored transcript with a link to Settings and no input', async () => {
		await renderChat(
			'no-provider',
			{ providerReady: false },
			{
				conversations: [{ id: 'c1', title: 'Existing chat' }],
				transcript: [userItem('Earlier question')],
			},
		);

		expect(await screen.findByText('Earlier question')).toBeInTheDocument();
		expect(
			screen.getByText('No language model configured. Research needs one.'),
		).toBeInTheDocument();
		expect(screen.getByRole('link', { name: 'Open Settings' })).toHaveAttribute(
			'href',
			'/settings',
		);
		expect(
			screen.queryByPlaceholderText('Ask about your documents...'),
		).not.toBeInTheDocument();
		expect(
			screen.queryByRole('button', { name: 'Send' }),
		).not.toBeInTheDocument();
	});

	it('renders an answer as prose and the question as a message', async () => {
		await renderChat(
			'answer',
			{},
			{
				conversations: [{ id: 'c1', title: 'Existing chat' }],
				transcript: [
					userItem('What changed in 2024?'),
					item('1-0', 'assistant_text', {
						text: 'Emissions fell by 4%.',
					}),
				],
			},
		);

		expect(
			await screen.findByText('What changed in 2024?'),
		).toBeInTheDocument();
		expect(screen.getByText('Emissions fell by 4%.')).toBeInTheDocument();
	});

	it('shows unverified wording as a safe clickable quotation linked to the entire tool passage', async () => {
		const quote = 'Cafè <img onerror="untrusted()"> & *text*';
		const { citation } = evidenceRef();
		await renderChat(
			'unverified-quote',
			{},
			{
				conversations: [{ id: 'c1', title: 'Existing chat' }],
				transcript: [
					item('1-0', 'assistant_text', {
						text: 'The document says [[insight-citation:0]]. [Unsafe link](javascript:untrusted) <img src="https://example.com/image.jpg">',
						answer_citations: [
							{ quote, verified: false, citation, ranges: [citation] },
						],
					}),
				],
			},
		);
		const link = screen.getByRole('link', { name: `“${quote}” (Unverified)` });
		expect(link).toHaveAttribute(
			'href',
			'/collections/col1/documents/doc-1?rev=rev-1&start=100&end=120',
		);
		expect(link).toBeVisible();
		expect(screen.getAllByRole('link')).toEqual([link]);
		expect(screen.queryByRole('img')).not.toBeInTheDocument();
	});

	it('merges a tool call and its result into one collapsed step', async () => {
		await renderChat(
			'paired',
			{},
			{
				conversations: [{ id: 'c1', title: 'Existing chat' }],
				transcript: [
					userItem('Question'),
					toolCall('1-0', 'search', { query: 'climate budget' }),
					toolResult(
						'2-0',
						'search',
						{ total_hits: 1 },
						{ evidence: [evidenceRef({}, 'the climate budget')] },
					),
				],
			},
		);

		const label = await screen.findByText('Search “climate budget”');
		const details = label.closest('details');
		expect(details).not.toHaveAttribute('open');
		expect(details?.querySelector('summary')).toHaveTextContent(
			'Search “climate budget”',
		);
		expect(screen.getByText('1 reference')).toBeInTheDocument();
		expect(screen.queryByText(/^Tool:/)).not.toBeInTheDocument();
		expect(screen.queryByText(/^Tool result:/)).not.toBeInTheDocument();
		expect(screen.queryByText('the climate budget')).not.toBeVisible();

		await fireEvent.click(label);
		expect(screen.getByText('the climate budget')).toBeVisible();
		expect(screen.getByText(/query:/)).toBeVisible();
	});

	it('links a stored reference to the exact revision-bound byte range', async () => {
		const quote = 'naïve café — 東京';
		await renderChat(
			'document-links',
			{},
			{
				conversations: [{ id: 'c1', title: 'Existing chat' }],
				transcript: [
					toolCall('1-0', 'search', { query: 'needle' }),
					toolResult(
						'2-0',
						'search',
						{ total_hits: 2 },
						{
							evidence: [
								evidenceRef(
									{
										document_id: 'doc-1',
										document_name: 'report.pdf',
										revision: 'rev/1:a',
										start_byte: 40,
										end_byte: 55,
									},
									quote,
								),
								evidenceRef({
									document_id: 'doc-2',
									document_name: 'notes.txt',
									revision: 'rev-2',
									start_byte: 0,
									end_byte: 0,
								}),
							],
						},
					),
				],
			},
		);

		const label = await screen.findByText('Search “needle”');
		await fireEvent.click(label);

		const [quoted, filenameOnly] = screen.getAllByRole('link');

		const href = new URL(quoted.getAttribute('href')!, 'http://localhost');
		expect(href.pathname).toBe('/collections/col1/documents/doc-1');
		expect(href.searchParams.get('rev')).toBe('rev/1:a');
		expect(href.searchParams.get('start')).toBe('40');
		expect(href.searchParams.get('end')).toBe('55');
		expect(href.searchParams.has('q')).toBe(false);
		expect(quoted).toHaveTextContent('report.pdf');
		expect(quoted).toHaveTextContent(quote);
		expect(quoted).not.toHaveTextContent(/Page/);

		const filenameHref = new URL(
			filenameOnly.getAttribute('href')!,
			'http://localhost',
		);
		expect(filenameHref.pathname).toBe('/collections/col1/documents/doc-2');
		expect(filenameHref.searchParams.get('rev')).toBe('rev-2');
		expect(filenameHref.searchParams.has('start')).toBe(false);
		expect(filenameHref.searchParams.has('end')).toBe(false);
		expect(filenameOnly).toHaveTextContent('notes.txt');
		expect(filenameOnly.textContent?.trim()).toBe('notes.txt');
	});

	it('builds no references from a plausible tool result', async () => {
		await renderChat(
			'no-fabrication',
			{},
			{
				conversations: [{ id: 'c1', title: 'Existing chat' }],
				transcript: [
					toolCall('1-0', 'search', { query: 'needle' }),
					// An output that looks like a citation but carries no typed
					// evidence: nothing is synthesised from its text.
					toolResult('2-0', 'search', {
						total_hits: 1,
						hits: [
							{
								document_id: 'doc-1',
								document_name: 'report.pdf',
								revision: 'rev-1',
								start_byte: 40,
								end_byte: 55,
								quote: 'needle & thread',
							},
						],
					}),
				],
			},
		);

		const label = await screen.findByText('Search “needle”');
		expect(screen.queryByText(/references?$/)).not.toBeInTheDocument();
		await fireEvent.click(label);

		expect(screen.queryByRole('link')).not.toBeInTheDocument();
		expect(screen.getByText(/needle & thread/)).toBeInTheDocument();
	});

	it('shows a running step while its result is pending', async () => {
		await renderChat(
			'running',
			{},
			{
				conversations: [{ id: 'c1', title: 'Existing chat' }],
				transcript: [toolCall('1-0', 'search', { query: 'climate' })],
			},
		);

		expect(await screen.findByText('Search “climate”')).toBeInTheDocument();
		expect(screen.getByRole('status', { name: 'Running' })).toBeVisible();
		expect(screen.queryByText(/references?$/)).not.toBeInTheDocument();
	});

	it('opens a failed step with its message and no result hint', async () => {
		await renderChat(
			'failed',
			{},
			{
				conversations: [{ id: 'c1', title: 'Existing chat' }],
				transcript: [
					toolCall('1-0', 'search', { query: 'climate' }),
					toolResult(
						'2-0',
						'search',
						{ hits: [{}] },
						{ is_error: true, text: 'index unavailable' },
					),
				],
			},
		);

		const message = await screen.findByText('index unavailable');
		expect(message).toBeVisible();
		expect(message.closest('details')).toHaveAttribute('open');
		expect(screen.getByRole('img', { name: 'Failed' })).toBeVisible();
		expect(screen.queryByRole('link')).not.toBeInTheDocument();
		expect(screen.queryByText(/references?$/)).not.toBeInTheDocument();
		expect(
			screen.queryByRole('status', { name: 'Running' }),
		).not.toBeInTheDocument();
	});

	it('labels a source read and offers the passage it returned', async () => {
		await renderChat(
			'read-source',
			{},
			{
				conversations: [{ id: 'c1', title: 'Existing chat' }],
				transcript: [
					toolCall('1-0', 'read', {
						document_id: 'doc-1',
						start_byte: 400,
						end_byte: 452,
					}),
					toolResult(
						'2-0',
						'read',
						{ citation: {} },
						{
							evidence: [
								evidenceRef(
									{
										document_name: 'report.pdf',
										revision: 'rev-1',
										start_byte: 400,
										end_byte: 452,
									},
									'excerpt text',
								),
							],
						},
					),
				],
			},
		);

		const label = await screen.findByText('Read source');
		expect(label.closest('details')).not.toHaveAttribute('open');

		await fireEvent.click(label);
		const link = screen.getByRole('link', { name: /report\.pdf/ });
		const href = new URL(link.getAttribute('href')!, 'http://localhost');
		expect(href.searchParams.get('start')).toBe('400');
		expect(href.searchParams.get('end')).toBe('452');
		expect(link).toHaveTextContent('excerpt text');
	});

	it('shows evidence that streamed in and keeps it across the commit', async () => {
		await renderChat(
			'streamed-evidence',
			{},
			{
				conversations: [{ id: 'c1', title: 'Existing chat' }],
				transcript: [],
			},
		);

		// Both streamed items belong to the in-flight run.
		const call = {
			...toolCall('0-0', 'search', { query: 'climate' }),
			provisional: true,
		};
		const result = toolResult(
			'1-0',
			'search',
			{ total_hits: 1 },
			{
				provisional: true,
				evidence: [evidenceRef({}, 'the climate budget')],
			},
		);
		chat.applyEvent({ type: 'item_upserted', item: call });
		chat.applyEvent({ type: 'item_upserted', item: result });

		const label = await screen.findByText('Search “climate”');
		await fireEvent.click(label);
		expect(screen.getByText('the climate budget')).toBeVisible();

		// The committing run replaces its provisional items with the stored ones,
		// and the reconciliation reload re-reads the same evidence.
		const committed = [
			{ ...call, provisional: false },
			{ ...result, provisional: false },
		];
		mockIPC((cmd) => {
			if (cmd === 'load_conversation') {
				return {
					id: 'c1',
					collection_id: 'streamed-evidence',
					title: 'Existing chat',
					transcript: committed,
				};
			}
			if (cmd === 'list_providers') return [];
		});
		chat.applyEvent({ type: 'run_finished', items: committed });

		await waitFor(() => expect(chat.getItems()).toEqual(committed));
		expect(screen.getAllByRole('link')).toHaveLength(1);
		expect(screen.getByText('the climate budget')).toBeVisible();
	});

	it('renders an unknown tool from its name and parsed arguments', async () => {
		await renderChat(
			'unknown-tool',
			{},
			{
				conversations: [{ id: 'c1', title: 'Existing chat' }],
				transcript: [
					toolCall('1-0', 'web_fetch', {
						url: 'https://example.com',
						depth: 2,
					}),
				],
			},
		);

		expect(
			await screen.findByText('Web fetch: url: https://example.com, depth: 2'),
		).toBeInTheDocument();
	});

	it('renders streaming reasoning as just Thought with a spinner', async () => {
		await renderChat(
			'reasoning-streaming',
			{},
			{
				conversations: [{ id: 'c1', title: 'Existing chat' }],
				transcript: [
					item('1-0', 'reasoning', {
						text: 'Looking',
						streaming: true,
					}),
				],
			},
		);

		const label = await screen.findByText('Thought');
		expect(label).toBeVisible();
		expect(label.closest('summary')).toHaveTextContent(/^Thought$/);
		expect(screen.queryByText('Reasoning')).not.toBeInTheDocument();
		expect(screen.getByRole('status', { name: 'Thinking' })).toBeVisible();
		expect(label.closest('details')).not.toHaveAttribute('open');
	});

	it('follows new content only while the transcript is at its end', async () => {
		await renderChat(
			'scrolled-up',
			{},
			{
				conversations: [{ id: 'c1', title: 'Existing chat' }],
				transcript: [userItem('Earlier question')],
			},
		);

		const transcript = await screen.findByRole('log');
		scrollableTranscript(transcript);

		// Reader parks well above the end of the conversation.
		transcript.scrollTop = 800;
		chat.applyEvent({
			type: 'item_upserted',
			item: item('1-0', 'assistant_text', {
				text: 'Emissions fell',
				streaming: true,
			}),
		});
		await screen.findByText('Emissions fell');
		expect(transcript.scrollTop).toBe(800);

		// Back at the end, the transcript follows the newest content again.
		transcript.scrollTop = 1600;
		chat.applyEvent({
			type: 'item_upserted',
			item: item('1-0', 'assistant_text', {
				text: 'Emissions fell by 4%',
				streaming: true,
			}),
		});
		await screen.findByText('Emissions fell by 4%');
		await waitFor(() => expect(transcript.scrollTop).toBe(2000));
	});

	it('previews completed reasoning on one line', async () => {
		await renderChat(
			'reasoning-complete',
			{},
			{
				conversations: [{ id: 'c1', title: 'Existing chat' }],
				transcript: [
					item('1-0', 'reasoning', {
						text: 'Looking\naround for clues',
					}),
				],
			},
		);

		const label = await screen.findByText('Thought');
		expect(label.closest('summary')).toHaveTextContent(
			'Thought Looking around for clues',
		);
		expect(
			screen.queryByRole('status', { name: 'Thinking' }),
		).not.toBeInTheDocument();
		expect(label.closest('details')).not.toHaveAttribute('open');
	});
});
