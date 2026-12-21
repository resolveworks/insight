import { describe, it, expect, afterEach, beforeEach } from 'vitest';
import {
	act,
	render,
	screen,
	cleanup,
	fireEvent,
	waitFor,
	within,
} from '@testing-library/svelte';
import type { Channel } from '@tauri-apps/api/core';
import { mockIPC } from '@tauri-apps/api/mocks';
import Chat from './Chat.svelte';
import type { ProviderStatus } from '#lib/api/provider.js';
import { searchCoverage } from '../../tests/fixtures/pipeline';
import * as chat from '#lib/stores/conversations.svelte.js';
import type {
	ChatEvent,
	Citation,
	ConversationSummary,
	PassageRef,
	ToolActivity,
	TranscriptItem,
	TranscriptKind,
} from '#lib/types/chat.js';

const collection = {
	id: 'col1',
	name: 'Climate Research',
	file_count: 2,
};

const props = {
	collection,
	provider: {
		vendor: 'openai',
		name: 'OpenAI',
		model: 'private-model',
		protocol: null,
		has_api_key: true,
		base_url: 'https://gateway.example:9000/v1',
		destination: 'gateway.example:9000',
		error: null,
	} as ProviderStatus | null,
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
		activity: null,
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
			file_id: 'doc-1',
			file_name: 'report.pdf',
			revision: 'rev-1',
			start_byte: 100,
			end_byte: 120,
			...citation,
		},
		segments: quote === undefined ? [] : [{ text: quote, highlight: true }],
	};
}

const userItem = (text: string) => item('0-0', 'user_text', { text });

const toolCall = (key: string, name: string, args: unknown): TranscriptItem =>
	item(key, 'tool_call', {
		name,
		text: JSON.stringify(args, null, 2),
	});

const toolResult = (key: string, name: string, activity: ToolActivity) =>
	item(key, 'tool_result', { name, activity });

function read(key: string, text: string, citation: Partial<Citation> = {}) {
	const passage = evidenceRef(citation);
	passage.segments = [{ text, highlight: false }];
	return [
		toolCall(`${key}-0`, 'read_document', {
			document: passage.citation.file_id,
		}),
		toolResult(`${key}-1`, 'read_document', { kind: 'read', passage }),
	];
}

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
	it('discloses the next recipient and custom destination when continuing a conversation', async () => {
		await renderChat(
			'recipient',
			{},
			{
				conversations: [{ id: 'c1', title: 'Existing chat' }],
				transcript: [userItem('Earlier question')],
			},
		);
		expect(await screen.findByText('Earlier question')).toBeVisible();
		expect(
			screen.getByText(/Conversation history and retrieved evidence/),
		).toHaveTextContent(
			'Conversation history and retrieved evidence go to gateway.example:9000.',
		);
		expect(
			screen.getByRole('link', { name: 'OpenAI · private-model' }),
		).toHaveAttribute('href', '/settings');
	});

	it('directs an empty collection to Files before model setup', async () => {
		await renderChat('empty-state', {
			collection: { ...collection, file_count: 0 },
			provider: null,
		});
		expect(screen.getByRole('link', { name: 'Open Files' })).toHaveAttribute(
			'href',
			'/collections/col1/files',
		);
		expect(screen.queryByRole('textbox')).not.toBeInTheDocument();
	});

	it('offers model setup instead of an unusable prompt for an empty conversation', async () => {
		await renderChat('setup', { provider: null });
		expect(
			screen.getByText('Choose a language model to start researching'),
		).toBeVisible();
		expect(screen.getByRole('link', { name: 'Open Settings' })).toHaveAttribute(
			'href',
			'/settings',
		);
		expect(screen.queryByRole('textbox')).not.toBeInTheDocument();
	});

	it('shows a stored transcript with a link to Settings and no input', async () => {
		await renderChat(
			'no-provider',
			{ provider: null },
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

	it('keeps citations in answer tables linked to the recorded evidence', async () => {
		const { citation } = evidenceRef({ end_byte: 126 });
		await renderChat(
			'answer-table',
			{},
			{
				conversations: [{ id: 'c1', title: 'Existing chat' }],
				transcript: [
					item('1-0', 'assistant_text', {
						text: '| Item | Evidence |\n| --- | --- |\n| Drainage | [@103#108] |',
						answer_citations: [
							['[@103#108]', { citation, text: 'an additional $4.2 million' }],
						],
					}),
				],
			},
		);
		const table = await screen.findByRole('table');
		const link = within(table).getByRole('link', { name: '[1]' });
		expect(link).toHaveAttribute(
			'title',
			'report.pdf\nan additional $4.2 million',
		);
		expect(link).toHaveAttribute(
			'href',
			'/collections/col1/research?source=doc-1&rev=rev-1&start=100&end=126',
		);
	});

	it('exposes exact evidence as a native tooltip without rendering it as markup or inline prose', async () => {
		const text = 'Café <img onerror="untrusted()"> & *text*\nNext line.';
		const { citation } = evidenceRef({
			file_name: '“Report” & "Notes".pdf',
			end_byte: 100 + new TextEncoder().encode(text).length,
		});
		await renderChat(
			'citation-tooltip',
			{},
			{
				conversations: [{ id: 'c1', title: 'Existing chat' }],
				transcript: [
					item('1-0', 'assistant_text', {
						text: 'The file says [@103#108]. [Unsafe link](javascript:untrusted) <img src="https://example.com/image.jpg">',
						answer_citations: [['[@103#108]', { citation, text }]],
					}),
				],
			},
		);
		const link = screen.getByRole('link', { name: '[1]' });
		expect(link).toHaveAttribute('title', `${citation.file_name}\n${text}`);
		expect(link).toHaveAccessibleDescription(/Next line\./);
		expect(screen.queryByText(/Café/)).not.toBeInTheDocument();
		expect(within(screen.getByRole('log')).getAllByRole('link')).toEqual([
			link,
		]);
		expect(screen.queryByRole('img')).not.toBeInTheDocument();
	});

	it('links a document beside a paragraph citation', async () => {
		const { citation } = evidenceRef();
		const fileName = 'Report & <Notes> "2024".pdf';
		const document = {
			collection_id: 'col1',
			file_id: 'doc-2',
			file_name: fileName,
		};
		await renderChat(
			'document-reference',
			{},
			{
				conversations: [{ id: 'c1', title: 'Existing chat' }],
				transcript: [
					item('1-0', 'assistant_text', {
						text: '“See [7] and [4#5].” [@7][@4#5]. Again [@7]. [7](https://example.org)',
						answer_citations: [
							['[@7]', { citation: document }],
							['[@4#5]', { citation, text: 'Drainage' }],
							['[@7]', { citation: document }],
						],
					}),
				],
			},
		);
		expect(screen.getByText(/“See \[7\] and \[4#5\]\.”/)).toBeVisible();
		const link = screen.getByRole('link', { name: '[1]' });
		expect(link).toHaveAttribute(
			'href',
			'/collections/col1/research?source=doc-2',
		);
		expect(link).toHaveAttribute('title', fileName);
		expect(screen.getByRole('link', { name: '[3]' })).toHaveAttribute(
			'href',
			'/collections/col1/research?source=doc-2',
		);
		expect(screen.getByRole('link', { name: '7' })).toHaveAttribute(
			'href',
			'https://example.org',
		);
		expect(screen.getByRole('link', { name: '[2]' })).toHaveAttribute(
			'href',
			'/collections/col1/research?source=doc-1&rev=rev-1&start=100&end=120',
		);
	});

	it('numbers text and figure citations across answer blocks and resets for the next answer', async () => {
		const { citation } = evidenceRef({ end_byte: 108 });
		const answer = item('1-0', 'assistant_text', {
			text: 'The report describes drainage. [@4#5]',
			answer_citations: [['[@4#5]', { citation, text: 'Drainage' }]],
		});
		await renderChat(
			'numbered-citations',
			{},
			{
				conversations: [{ id: 'c1', title: 'Existing chat' }],
				transcript: [
					userItem('What does the report say?'),
					answer,
					item('1-1', 'reasoning', { text: 'Looking at the diagram' }),
					item('2-0', 'assistant_text', {
						text: 'It includes a diagram (`[@103#108]`).',
						answer_citations: [
							[
								'[@103#108]',
								{
									citation: { ...citation, start_byte: 200, end_byte: 219 },
									text: '![Diagram](map.png)',
								},
							],
						],
					}),
					item('3-0', 'user_text', { text: 'What did it describe again?' }),
					{ ...answer, key: '4-0' },
				],
			},
		);
		const links = within(screen.getByRole('log')).getAllByRole('link');
		expect(links.map((link) => link.textContent)).toEqual([
			'[1]',
			'[2]',
			'[1]',
		]);
		expect(links[1]).toHaveAccessibleDescription(
			'report.pdf\n![Diagram](map.png)',
		);
	});

	it('shows ranked filenames and match counts without inline search excerpts', async () => {
		const ref = evidenceRef({ end_byte: 118 });
		ref.segments = [
			{ text: 'Before ', highlight: false },
			{ text: 'the climate budget', highlight: true },
			{ text: ' and after', highlight: false },
		];
		await renderChat(
			'paired',
			{},
			{
				conversations: [{ id: 'c1', title: 'Existing chat' }],
				transcript: [
					userItem('Question'),
					toolCall('1-0', 'search_collection', {
						query: 'climate budget',
						offset: 25,
					}),
					toolResult('2-0', 'search_collection', {
						kind: 'search',
						hits: [{ ...ref, match_count: 600, partially_indexed: true }],
						total_hits: 81,
						more: true,
						coverage: searchCoverage({ partial: 1 }),
					}),
				],
			},
		);
		const label = await screen.findByText('Searched “climate budget”');
		expect(screen.getByText('1 of 81 files')).toBeVisible();
		expect(screen.getByText('report.pdf')).not.toBeVisible();
		await fireEvent.click(label);
		expect(
			screen.getByRole('link', { name: /report.pdf.*600 matches/ }),
		).toBeVisible();
		expect(screen.queryByText('the climate budget')).not.toBeInTheDocument();
		expect(screen.getByText(/Ranked files skipped: 25/)).toBeVisible();
		expect(screen.getByText(/More files were available/)).toBeVisible();
		expect(screen.getByText(/Search coverage was incomplete/)).toBeVisible();
		expect(screen.queryByText(/query:|offset:/)).not.toBeInTheDocument();
	});

	it('links a stored reference to the exact revision-bound byte range', async () => {
		const quote = 'naïve café — 東京';
		const match = evidenceRef(
			{ revision: 'rev/1:a', start_byte: 40, end_byte: 63 },
			quote,
		);
		await renderChat(
			'file-links',
			{},
			{
				conversations: [{ id: 'c1', title: 'Existing chat' }],
				transcript: [
					toolCall('1-0', 'search_collection', { query: 'needle' }),
					toolResult('2-0', 'search_collection', {
						kind: 'search',
						total_hits: 1,
						more: false,
						coverage: searchCoverage(),
						hits: [{ ...match, match_count: 1, partially_indexed: false }],
					}),
				],
			},
		);

		const label = await screen.findByText('Searched “needle”');
		await fireEvent.click(label);

		const quoted = within(screen.getByRole('log')).getByRole('link');

		const href = new URL(quoted.getAttribute('href')!, 'http://localhost');
		expect(href.pathname).toBe('/collections/col1/research');
		expect(href.searchParams.get('source')).toBe('doc-1');
		expect(href.searchParams.get('rev')).toBe('rev/1:a');
		expect(href.searchParams.get('start')).toBe('40');
		expect(href.searchParams.get('end')).toBe('63');
		expect(href.searchParams.has('q')).toBe(false);
		expect(quoted).toHaveTextContent('report.pdf');
		expect(quoted).not.toHaveTextContent(quote);
		expect(quoted).toHaveTextContent('1 match');
		expect(quoted).not.toHaveTextContent(/Page/);
	});

	it('opens each find match at its byte range in the searched revision', async () => {
		const query = 'needle';
		const revision = 'retained-root';
		const matches = [
			evidenceRef({ revision, start_byte: 32, end_byte: 38 }, query),
			evidenceRef({ revision, start_byte: 150, end_byte: 156 }, query),
		];
		matches[0].segments = [
			{ text: 'Thread the ', highlight: false },
			{ text: 'needle', highlight: true },
			{ text: ' carefully.', highlight: false },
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
						offset: 25,
					}),
					toolResult('2-0', 'find_in_document', {
						kind: 'find',
						partially_indexed: true,
						coverage: searchCoverage({ partial: 1 }),
						passages: matches,
						more: false,
					}),
				],
			},
		);

		const label = await screen.findByText('Found “needle” in report.pdf');
		expect(screen.getByText('2 matches')).toBeVisible();
		await fireEvent.click(label);
		expect(screen.getByText('Matches skipped: 25')).toBeVisible();
		expect(
			screen.getByText('Only part of this file was indexed.'),
		).toBeVisible();
		const links = within(screen.getByRole('log')).getAllByRole('link');
		expect(links[0]).toHaveTextContent('Thread the needle carefully.');
		expect(
			within(links[0]).getByText('needle', { selector: 'mark' }),
		).toBeVisible();
		expect(links[1]).toHaveAccessibleName('needle');
		expect(links.map((link) => link.getAttribute('href'))).toEqual([
			'/collections/col1/research?source=doc-1&rev=retained-root&start=32&end=38',
			'/collections/col1/research?source=doc-1&rev=retained-root&start=150&end=156',
		]);
	});

	it('shows empty search results separately from failures, paired in call order', async () => {
		await renderChat(
			'empty-search',
			{},
			{
				conversations: [{ id: 'c1', title: 'Existing chat' }],
				transcript: [
					toolCall('1-0', 'search_collection', { query: 'no hits' }),
					toolCall('1-1', 'search_collection', { query: 'failed query' }),
					toolResult('2-0', 'search_collection', {
						kind: 'search',
						hits: [],
						total_hits: 0,
						more: false,
						coverage: searchCoverage({
							catalog: 'incomplete',
							evidence: 'incomplete',
						}),
					}),
					item('2-1', 'tool_result', {
						name: 'search_collection',
						text: 'Search interrupted',
						is_error: true,
					}),
				],
			},
		);
		const empty = await screen.findByText('Searched “no hits”');
		expect(empty).toBeVisible();
		expect(screen.getByText('No results')).toBeVisible();
		expect(screen.getByText('Search interrupted')).toBeVisible();
		expect(
			screen.getByText(
				'Search results may have been incomplete or out of date.',
			),
		).toBeVisible();
		expect(
			within(screen.getByRole('log')).queryByRole('link'),
		).not.toBeInTheDocument();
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

		expect(await screen.findByText('Searching “climate”…')).toBeInTheDocument();
		expect(screen.getByRole('status', { name: 'Running' })).toBeVisible();
		expect(screen.queryByText(/references?$/)).not.toBeInTheDocument();
	});

	it('shows a failed step inline with its message and no result hint', async () => {
		await renderChat(
			'failed',
			{},
			{
				conversations: [{ id: 'c1', title: 'Existing chat' }],
				transcript: [
					toolCall('1-0', 'search_collection', { query: 'climate' }),
					item('2-0', 'tool_result', {
						name: 'search_collection',
						text: 'search query failed',
						is_error: true,
					}),
				],
			},
		);

		const message = await screen.findByText('search query failed');
		expect(message).toBeVisible();
		expect(screen.getByRole('img', { name: 'Failed' })).toBeVisible();
		expect(
			within(screen.getByRole('log')).queryByRole('link'),
		).not.toBeInTheDocument();
		expect(screen.queryByText(/references?$/)).not.toBeInTheDocument();
		expect(
			screen.queryByRole('status', { name: 'Running' }),
		).not.toBeInTheDocument();
	});

	it('links single reads directly and groups passage openings in read order by extraction', async () => {
		const long = 'First line\nSecond line\nThird line\nFourth line';
		await renderChat(
			'grouped-reads',
			{},
			{
				conversations: [{ id: 'c1', title: 'Existing chat' }],
				transcript: [
					...read('1', long, { start_byte: 400, end_byte: 444 }),
					...read('2', 'Earlier in the report', {
						start_byte: 0,
						end_byte: 21,
					}),
					...read('3', 'Other extraction', { revision: 'rev-2' }),
					...read('4', 'Same name, different file', {
						revision: 'rev-2',
						file_id: 'other',
					}),
				],
			},
		);
		const rows = await screen.findAllByText('Read report.pdf');
		expect(rows).toHaveLength(3);
		expect(rows[0].closest('summary')).toHaveTextContent('2 passages');
		const direct = screen.getAllByRole('link', { name: 'Read report.pdf' });
		expect(direct.map((link) => link.getAttribute('href'))).toEqual([
			'/collections/col1/research?source=doc-1&rev=rev-2&start=100&end=120',
			'/collections/col1/research?source=other&rev=rev-2&start=100&end=120',
		]);
		expect(screen.queryByText('Other extraction')).not.toBeInTheDocument();
		await fireEvent.click(rows[0]);
		const links = within(rows[0].closest('details')!).getAllByRole('link');
		expect(links).toHaveLength(2);
		expect(links[0]).toHaveAccessibleName('First line');
		expect(links[1]).toHaveTextContent('Earlier in the report');
		expect(links.map((link) => link.getAttribute('href'))).toEqual([
			'/collections/col1/research?source=doc-1&rev=rev-1&start=400&end=444',
			'/collections/col1/research?source=doc-1&rev=rev-1&start=0&end=21',
		]);
	});

	it('keeps reasoning, figures, failures, searches and prose between reads', async () => {
		await renderChat(
			'read-boundaries',
			{},
			{
				conversations: [{ id: 'c1', title: 'Existing chat' }],
				transcript: [
					...read('1', 'One'),
					item('2', 'reasoning', { text: 'Compare estimates.' }),
					...read('3', 'Two'),
					toolCall('4', 'view_image', { image: '1#2' }),
					toolResult('5', 'view_image', {
						kind: 'figure',
						figure: {
							collection_id: 'col1',
							file_id: 'doc-1',
							revision: 'rev-1',
							occurrence: 1,
						},
						image_supplied: false,
					}),
					...read('6', 'Three'),
					toolCall('7', 'read_document', { document: 'doc-1' }),
					item('8', 'tool_result', {
						name: 'read_document',
						is_error: true,
						text: 'Could not read the passage',
					}),
					...read('9', 'Four'),
					toolCall('10', 'search_collection', { query: 'budget' }),
					toolResult('11', 'search_collection', {
						kind: 'search',
						total_hits: 0,
						hits: [],
						more: false,
						coverage: searchCoverage(),
					}),
					...read('12', 'Five'),
					item('13', 'assistant_text', { text: 'Checking again.' }),
					...read('14', 'Six'),
				],
			},
		);
		expect(await screen.findAllByText('Read report.pdf')).toHaveLength(7);
		expect(screen.getByText('Could not read the passage')).toBeVisible();
		expect(screen.getByText('Reasoned')).toBeVisible();
		expect(screen.getByText('Checking again.')).toBeVisible();
		expect(screen.getByText('Image not supplied')).toBeVisible();
		expect(
			screen.getByRole('link', { name: /Requested image 2 in report.pdf/ }),
		).toHaveAttribute(
			'href',
			'/collections/col1/research?source=doc-1&rev=rev-1&figure=1',
		);
	});

	it('lists filenames without per-file statuses or identifiers', async () => {
		await renderChat(
			'list-preview',
			{},
			{
				conversations: [{ id: 'c1', title: 'Existing chat' }],
				transcript: [
					toolCall('1', 'browse_collection', {
						filename: 'report',
						offset: 25,
					}),
					toolResult('2', 'browse_collection', {
						kind: 'browse',
						total: 26,
						next_offset: null,
						coverage: searchCoverage({ waiting: 1 }),
						files: [
							{
								id: 'doc-1',
								name: 'Report.docx',
								membership: { state: 'active' },
								status: { status: 'selected', mime: 'text/plain' },
								imported_at: null,
								imported_by: null,
								partially_indexed: null,
							},
						],
					}),
				],
			},
		);
		expect(await screen.findByText('1 of 26 files')).toBeVisible();
		await fireEvent.click(
			screen.getByText('Browsed filenames matching “report”'),
		);
		expect(screen.getByText('Documents skipped: 25')).toBeVisible();
		expect(screen.getByText('Report.docx')).toBeVisible();
		expect(screen.queryByText('Waiting for content')).not.toBeInTheDocument();
		expect(screen.getByText(/Awaiting content: 1/)).toBeVisible();
		expect(screen.queryByText(/doc-1/)).not.toBeInTheDocument();
	});

	it('keeps reasoning and grouped reads open while streaming and committing', async () => {
		await renderChat(
			'live-activity',
			{},
			{
				conversations: [{ id: 'c1', title: 'Existing chat' }],
				transcript: [
					...read('previous', 'Earlier passage', {
						file_name: 'earlier.pdf',
					}),
					item('answer', 'assistant_text', { text: 'Earlier answer' }),
				],
			},
		);
		let channel: Channel<ChatEvent>;
		mockIPC((cmd, args) => {
			if (cmd === 'send_message')
				channel = (args as { onEvent: Channel<ChatEvent> }).onEvent;
		});
		await fireEvent.input(screen.getByRole('textbox'), {
			target: { value: 'Question' },
		});
		await fireEvent.click(screen.getByRole('button', { name: 'Send' }));
		const upsert = (value: TranscriptItem) =>
			act(() =>
				channel.onmessage({
					type: 'item_upserted',
					item: { ...value, provisional: true },
				}),
			);
		const question = userItem('Question');
		await upsert(question);
		await upsert(item('1', 'reasoning', { text: 'Looking', streaming: true }));
		expect(screen.getByRole('status', { name: 'Reasoning' })).toBeVisible();
		await fireEvent.click(screen.getByText('Reasoning…'));
		expect(screen.getByText('Looking')).toBeVisible();
		const reasoning = item('1', 'reasoning', {
			text: 'Looking around for clues',
		});
		await upsert({ ...reasoning, streaming: true });
		expect(screen.getByText(reasoning.text)).toBeVisible();
		await upsert(reasoning);
		expect(screen.getByText('Reasoned')).toBeVisible();
		const first = read('2', 'First passage');
		const second = read('3', 'Second passage');
		await upsert(first[0]);
		expect(screen.getByText('Reading earlier.pdf…')).toBeVisible();
		await upsert(first[1]);
		expect(screen.getByRole('link', { name: 'Read report.pdf' })).toBeVisible();
		await upsert(second[0]);
		expect(screen.getByText('Reading report.pdf…')).toBeVisible();
		await upsert(second[1]);
		await fireEvent.click(screen.getByText('2 passages'));
		expect(screen.getByText('Second passage')).toBeVisible();
		await act(() =>
			channel.onmessage({
				type: 'run_finished',
				items: [question, reasoning, ...first, ...second],
			}),
		);
		expect(screen.getByText(reasoning.text)).toBeVisible();
		expect(screen.getByText('First passage')).toBeVisible();
		expect(screen.getByText('Second passage')).toBeVisible();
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

	it('lets the reader expand completed reasoning without previewing it as a tool call', async () => {
		await renderChat(
			'reasoning-complete',
			{},
			{
				conversations: [{ id: 'c1', title: 'Existing chat' }],
				transcript: [
					item('1', 'reasoning', { text: 'Looking around for clues' }),
				],
			},
		);
		const label = await screen.findByText('Reasoned');
		expect(screen.getByText('Looking around for clues')).not.toBeVisible();
		await fireEvent.click(label);
		expect(screen.getByText('Looking around for clues')).toBeVisible();
	});
});
