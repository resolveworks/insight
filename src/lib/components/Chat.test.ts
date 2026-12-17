import { describe, it, expect, afterEach, beforeEach } from 'vitest';
import {
	act,
	render,
	screen,
	cleanup,
	fireEvent,
	waitFor,
} from '@testing-library/svelte';
import type { Channel } from '@tauri-apps/api/core';
import { mockIPC } from '@tauri-apps/api/mocks';
import Chat from './Chat.svelte';
import * as chat from '#lib/stores/conversations.svelte.js';
import type {
	ChatEvent,
	Citation,
	ConversationSummary,
	PassageRef,
	TranscriptItem,
	TranscriptKind,
} from '#lib/types/chat.js';

const collection = {
	id: 'col1',
	name: 'Climate Research',
	document_count: 2,
};

const props = {
	collection,
	providerReady: true,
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

function toolPassage(
	handle: string,
	citation: Citation,
	text: string,
	highlight: boolean,
	totalBytes = citation.end_byte,
) {
	return {
		handle,
		citation,
		segments: text ? [{ text, highlight }] : [],
		total_bytes: totalBytes,
		has_more_before: citation.start_byte > 0,
		has_more_after: citation.end_byte < totalBytes,
		figures: [],
	};
}

function searchOutput(
	hits: { passage: ReturnType<typeof toolPassage>; match_count: number }[],
) {
	return {
		total_hits: hits.length,
		next_offset: null,
		hits: hits.map((hit) => ({ score: 1, partially_indexed: false, ...hit })),
		coverage: {
			catalog: 'ready',
			evidence: 'ready',
			unnamed: 0,
			waiting: 0,
			partial: 0,
		},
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
	});

	await chat.initialize(collectionId, opts.conversations ?? []);
	const conversation = chat.getSelected();
	if (!conversation) throw new Error('Expected a selected conversation');
	render(Chat, { props: { ...props, ...overrides, conversation } });
}

describe('Chat', () => {
	it('directs an empty collection to Documents before model setup', async () => {
		await renderChat('empty-state', {
			collection: { ...collection, document_count: 0 },
			providerReady: false,
		});
		expect(
			screen.getByRole('link', { name: 'Open Documents' }),
		).toHaveAttribute('href', '/collections/col1/documents');
		expect(screen.queryByRole('textbox')).not.toBeInTheDocument();
	});

	it('offers model setup instead of an unusable prompt for an empty conversation', async () => {
		await renderChat('setup', { providerReady: false });
		expect(
			screen.getByText('Choose a language model to start researching'),
		).toBeVisible();
		expect(screen.getByRole('link', { name: 'Open Settings' })).toHaveAttribute(
			'href',
			'/settings',
		);
		expect(
			screen.queryByText('What would you like to know?'),
		).not.toBeInTheDocument();
		expect(screen.queryByRole('textbox')).not.toBeInTheDocument();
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
			screen.getByText(
				'Choose a language model to continue this conversation.',
			),
		).toBeInTheDocument();
		expect(screen.getByRole('link', { name: 'Open Settings' })).toHaveAttribute(
			'href',
			'/settings',
		);
		expect(screen.queryByRole('textbox')).not.toBeInTheDocument();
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
			'/collections/col1/research?source=doc-1&rev=rev-1&start=100&end=120',
		);
		expect(link).toBeVisible();
		expect(screen.getAllByRole('link')).toEqual([link]);
		expect(screen.queryByRole('img')).not.toBeInTheDocument();
	});

	it('shows one reference in the collapsed search step for a hit with many matches', async () => {
		const quote = 'the climate budget';
		const ref = evidenceRef({ end_byte: 118 }, quote);
		await renderChat(
			'paired',
			{},
			{
				conversations: [{ id: 'c1', title: 'Existing chat' }],
				transcript: [
					userItem('Question'),
					toolCall('1-0', 'search_collection', { query: 'climate budget' }),
					toolResult(
						'2-0',
						'search_collection',
						searchOutput([
							{
								match_count: 600,
								passage: toolPassage('p0-1', ref.citation, quote, true, 40_000),
							},
						]),
						{ evidence: [ref] },
					),
				],
			},
		);

		const label = await screen.findByText(
			'Search collection for “climate budget”',
		);
		const details = label.closest('details');
		expect(details).not.toHaveAttribute('open');
		expect(details?.querySelector('summary')).toHaveTextContent(
			'Search collection for “climate budget”',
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
		const match = evidenceRef(
			{ revision: 'rev/1:a', start_byte: 40, end_byte: 63 },
			quote,
		);
		const filenameMatch = evidenceRef({
			document_id: 'doc-2',
			document_name: 'notes.txt',
			revision: 'rev-2',
			start_byte: 0,
			end_byte: 0,
		});
		await renderChat(
			'document-links',
			{},
			{
				conversations: [{ id: 'c1', title: 'Existing chat' }],
				transcript: [
					toolCall('1-0', 'search_collection', { query: 'needle' }),
					toolResult(
						'2-0',
						'search_collection',
						searchOutput([
							{
								match_count: 1,
								passage: toolPassage('p0-1', match.citation, quote, true),
							},
							{
								match_count: 0,
								passage: toolPassage('p0-2', filenameMatch.citation, '', false),
							},
						]),
						{ evidence: [match, filenameMatch] },
					),
				],
			},
		);

		const label = await screen.findByText('Search collection for “needle”');
		await fireEvent.click(label);

		const [quoted, filenameOnly] = screen.getAllByRole('link');

		const href = new URL(quoted.getAttribute('href')!, 'http://localhost');
		expect(href.pathname).toBe('/collections/col1/research');
		expect(href.searchParams.get('source')).toBe('doc-1');
		expect(href.searchParams.get('rev')).toBe('rev/1:a');
		expect(href.searchParams.get('start')).toBe('40');
		expect(href.searchParams.get('end')).toBe('63');
		expect(href.searchParams.has('q')).toBe(false);
		expect(quoted).toHaveTextContent('report.pdf');
		expect(quoted).toHaveTextContent(quote);
		expect(quoted).not.toHaveTextContent(/Page/);

		const filenameHref = new URL(
			filenameOnly.getAttribute('href')!,
			'http://localhost',
		);
		expect(filenameHref.pathname).toBe('/collections/col1/research');
		expect(filenameHref.searchParams.get('source')).toBe('doc-2');
		expect(filenameHref.searchParams.get('rev')).toBe('rev-2');
		expect(filenameHref.searchParams.has('start')).toBe(false);
		expect(filenameHref.searchParams.has('end')).toBe(false);
		expect(filenameOnly).toHaveTextContent('notes.txt');
		expect(filenameOnly.textContent?.trim()).toBe('notes.txt');
	});

	it('opens each find match at its byte range in the searched revision', async () => {
		const query = 'needle';
		const revision = 'retained-root';
		const matches = [
			evidenceRef({ revision, start_byte: 32, end_byte: 38 }, query),
			evidenceRef({ revision, start_byte: 150, end_byte: 156 }, query),
		];
		await renderChat(
			'find-matches',
			{},
			{
				conversations: [{ id: 'c1', title: 'Existing chat' }],
				transcript: [
					toolCall('1-0', 'find_in_document', {
						query,
						document: 'doc-1',
						revision,
						offset: 25,
					}),
					toolResult(
						'2-0',
						'find_in_document',
						{
							next_offset: null,
							passages: matches.map((match, index) =>
								toolPassage(
									`p0-${index + 1}`,
									match.citation,
									query,
									true,
									156,
								),
							),
						},
						{ evidence: matches },
					),
				],
			},
		);

		const label = await screen.findByText('Find “needle” in document');
		expect(screen.getByText('2 references')).toBeVisible();
		await fireEvent.click(label);
		expect(screen.getByText('offset:')).toBeVisible();
		expect(
			screen
				.getAllByRole('link', { name: /report\.pdf.*needle/ })
				.map((link) => link.getAttribute('href')),
		).toEqual([
			'/collections/col1/research?source=doc-1&rev=retained-root&start=32&end=38',
			'/collections/col1/research?source=doc-1&rev=retained-root&start=150&end=156',
		]);
	});

	it('builds no references from a plausible tool result', async () => {
		await renderChat(
			'no-fabrication',
			{},
			{
				conversations: [{ id: 'c1', title: 'Existing chat' }],
				transcript: [
					toolCall('1-0', 'search_collection', { query: 'needle' }),
					// An output that looks like a citation but carries no typed
					// evidence: nothing is synthesised from its text.
					toolResult(
						'2-0',
						'search_collection',
						searchOutput([
							{
								match_count: 1,
								passage: toolPassage(
									'p0-1',
									evidenceRef({ start_byte: 40, end_byte: 55 }).citation,
									'needle & thread',
									true,
								),
							},
						]),
					),
				],
			},
		);

		const label = await screen.findByText('Search collection for “needle”');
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
				transcript: [
					toolCall('1-0', 'search_collection', { query: 'climate' }),
				],
			},
		);

		expect(
			await screen.findByText('Search collection for “climate”'),
		).toBeInTheDocument();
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
					toolCall('1-0', 'search_collection', { query: 'climate' }),
					toolResult('2-0', 'search_collection', 'search query failed', {
						is_error: true,
					}),
				],
			},
		);

		const message = await screen.findByText('search query failed');
		expect(message).toBeVisible();
		expect(message.closest('details')).toHaveAttribute('open');
		expect(screen.getByRole('img', { name: 'Failed' })).toBeVisible();
		expect(screen.queryByRole('link')).not.toBeInTheDocument();
		expect(screen.queryByText(/references?$/)).not.toBeInTheDocument();
		expect(
			screen.queryByRole('status', { name: 'Running' }),
		).not.toBeInTheDocument();
	});

	it('labels a document read and offers the passage it returned', async () => {
		const ref = evidenceRef({ start_byte: 400, end_byte: 412 });
		await renderChat(
			'read-source',
			{},
			{
				conversations: [{ id: 'c1', title: 'Existing chat' }],
				transcript: [
					toolCall('1-0', 'read_document', {
						document: 'doc-1',
						offset: 400,
						max_bytes: 12,
					}),
					toolResult(
						'2-0',
						'read_document',
						toolPassage('p0-1', ref.citation, 'excerpt text', false),
						{ evidence: [ref] },
					),
				],
			},
		);

		const label = await screen.findByText('Read document');
		expect(label.closest('details')).not.toHaveAttribute('open');

		await fireEvent.click(label);
		const link = screen.getByRole('link', { name: /report\.pdf/ });
		const href = new URL(link.getAttribute('href')!, 'http://localhost');
		expect(href.searchParams.get('start')).toBe('400');
		expect(href.searchParams.get('end')).toBe('412');
		expect(link).toHaveTextContent('report.pdf');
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

	it('follows a streaming answer only while reading at the bottom', async () => {
		await renderChat(
			'scrolled-up',
			{},
			{
				conversations: [{ id: 'c1', title: 'Existing chat' }],
				transcript: [userItem('Earlier question')],
			},
		);
		let channel: Channel<ChatEvent>;
		mockIPC((cmd, args) => {
			if (cmd === 'send_message')
				channel = (args as { onEvent: Channel<ChatEvent> }).onEvent;
		});
		const answer = (text: string) =>
			act(() =>
				channel.onmessage({
					type: 'item_upserted',
					item: item('1-0', 'assistant_text', {
						text,
						provisional: true,
						streaming: true,
					}),
				}),
			);
		await fireEvent.input(screen.getByRole('textbox'), {
			target: { value: 'Follow up' },
		});
		await fireEvent.click(screen.getByRole('button', { name: 'Send' }));
		const log = screen.getByRole('log');
		// jsdom doesn't lay out the transcript.
		Object.defineProperty(log, 'clientHeight', { value: 400 });
		Object.defineProperty(log, 'scrollHeight', { value: 2000 });
		log.scrollTop = 800;
		await answer('Emissions fell');
		expect(log.scrollTop).toBe(800);
		log.scrollTop = 1600;
		await answer('Emissions fell by 4%');
		await waitFor(() => expect(log.scrollTop).toBe(2000));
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
