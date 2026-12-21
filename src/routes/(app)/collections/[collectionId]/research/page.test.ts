import {
	describe,
	it,
	expect,
	beforeAll,
	beforeEach,
	afterEach,
	vi,
} from 'vitest';
import {
	act,
	cleanup,
	fireEvent,
	render,
	screen,
	waitFor,
	within,
} from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { goto } from '$app/navigation';
import type { Channel } from '@tauri-apps/api/core';
import type {
	ChatEvent,
	ConversationView,
	TranscriptItem,
} from '#lib/types/chat.js';
import type { FileExtraction } from '#lib/types/files.js';
import { mockIPC } from '@tauri-apps/api/mocks';
import { emit } from '@tauri-apps/api/event';
import { registerListeners } from '#lib/invalidation.js';
import {
	importing,
	pipelineProgress,
	searchCoverage,
} from '../../../../../tests/fixtures/pipeline';
import { page } from '$app/state';
import { load as rootLoad } from '../../../../+layout';
import { load as researchLayoutLoad } from './+layout';
import { load as researchLoad } from './+page';
import type { PageProps } from './$types';

const collection = {
	id: 'col1',
	name: 'Climate Research',
	file_count: 2,
};

const conversations = [{ id: 'c1', title: 'Local history' }];

const provider = {
	current: null,
	status: { family: null, model: null, error: null },
};

let Page: typeof import('./+page.svelte').default;

function mockDefaultIPC() {
	mockIPC((cmd) => {
		if (cmd === 'get_current_provider') return null;
		if (cmd === 'get_provider_status') {
			return { family: null, model: null, error: null };
		}
		if (cmd === 'load_conversation') {
			return {
				id: 'c1',
				collection_id: 'col1',
				title: 'Local history',
				transcript: [
					item({ key: '0-0', kind: 'user_text', text: 'Earlier question' }),
				],
			};
		}
		if (cmd === 'list_providers') return [];
	});
}

beforeAll(async () => {
	mockDefaultIPC();
	Page = (await import('./+page.svelte')).default;
});

beforeEach(() => {
	mockDefaultIPC();
});

afterEach(() => {
	cleanup();
	vi.mocked(goto).mockReset();
	vi.restoreAllMocks();
	vi.unstubAllGlobals();
});

function renderPage(data: PageProps['data']) {
	page.data = data;
	return render(Page, {
		props: { data, params: { collectionId: data.collection.id } },
	});
}

describe('Research conversations load', () => {
	it('registers its dependency and returns the collection’s conversations', async () => {
		mockIPC((cmd) => {
			if (cmd === 'list_conversations') return conversations;
		});
		const depends = vi.fn();

		const data = await researchLayoutLoad({
			params: { collectionId: 'col1' },
			depends,
		} as unknown as Parameters<typeof researchLayoutLoad>[0]);

		expect(depends).toHaveBeenCalledWith('app:conversations:col1');
		expect(data.conversations).toEqual(conversations);
	});
});

describe('Pending collection research workspace', () => {
	it('distinguishes a pending collection from one that needs files', async () => {
		const pending = {
			...collection,
			id: 'pending1',
			name: null,
			file_count: 0,
		};
		renderPage({
			collections: [pending],
			collection: pending,
			conversations: [],
			provider: readyProvider,
			providerError: null,
			update: Promise.resolve(null),
			source: null,
			progress: undefined,
		});

		expect(
			await screen.findByText('Waiting for collection data'),
		).toBeInTheDocument();
	});
});

describe('Research workspace without a chat provider', () => {
	it('keeps the local conversation sidebar available beside the Settings link', async () => {
		renderPage({
			collections: [collection],
			collection,
			conversations,
			provider,
			providerError: null,
			update: Promise.resolve(null),
			source: null,
			progress: undefined,
		});

		expect(await screen.findByText('Local history')).toBeInTheDocument();
		expect(
			screen.getByRole('button', { name: 'New conversation' }),
		).toBeInTheDocument();
		expect(await screen.findByText('Earlier question')).toBeInTheDocument();
		expect(
			await screen.findByRole('link', { name: 'Open Settings' }),
		).toHaveAttribute('href', '/settings');
		expect(
			screen.queryByRole('textbox', { name: 'Ask about your files' }),
		).not.toBeInTheDocument();
	});

	it('shows the Settings link when settings cannot be read', async () => {
		const reason = 'malformed settings file';
		mockIPC((cmd) => {
			if (cmd === 'get_current_provider')
				throw { code: 'storage_error', message: reason };
			if (cmd === 'get_provider_status')
				return { family: null, model: null, error: null };
			if (cmd === 'get_collections') return [collection];
			if (cmd === 'get_files') return [];
			if (cmd === 'list_providers') return [];
		});
		const depends = vi.fn();
		const data = (await rootLoad({
			depends,
		} as unknown as Parameters<typeof rootLoad>[0])) as PageProps['data'];
		renderPage({
			...data,
			source: null,
			collection,
			conversations: [],
		});

		expect(
			await screen.findByRole('link', { name: 'Open Settings' }),
		).toHaveAttribute('href', '/settings');
		expect(
			screen.queryByRole('textbox', { name: 'Ask about your files' }),
		).not.toBeInTheDocument();
	});
});

const readyProvider = {
	current: null,
	status: { family: 'openai', model: 'test-model', error: null },
} as const;

it('keeps unsent questions separate when switching between history and a new conversation', async () => {
	const user = userEvent.setup();
	const target = { ...collection, id: 'drafts' };
	renderPage({
		collections: [target],
		collection: target,
		conversations,
		provider: readyProvider,
		providerError: null,
		update: Promise.resolve(null),
		source: null,
		progress: undefined,
	});
	const field = () => screen.getByRole('textbox');
	const start = () =>
		user.click(screen.getByRole('button', { name: 'New conversation' }));
	await screen.findByText('Earlier question');
	await user.type(field(), 'Follow up');
	await start();
	expect(field()).toHaveFocus();
	expect(field()).toHaveValue('');
	await user.keyboard('Unsent question');
	await user.click(screen.getByRole('button', { name: 'Local history' }));
	await screen.findByText('Earlier question');
	expect(field()).toHaveValue('Follow up');
	await start();
	expect(field()).toHaveValue('Unsent question');
});

it('sends multiline questions with Enter and retains the text when sending fails', async () => {
	const user = userEvent.setup();
	const target = { ...collection, id: 'multiline' };
	const sent: string[] = [];
	mockIPC((cmd, args) => {
		if (cmd === 'start_chat')
			return {
				id: 'c2',
				title: 'New',
				collection_id: target.id,
				transcript: [],
			};
		if (cmd === 'send_message') {
			sent.push((args as { message: string }).message);
			throw { message: 'Unavailable' };
		}
	});
	renderPage({
		collections: [target],
		collection: target,
		conversations: [],
		provider: readyProvider,
		providerError: null,
		update: Promise.resolve(null),
		source: null,
		progress: undefined,
	});
	const field = await screen.findByRole('textbox', {
		name: 'Ask about your files',
	});
	expect(screen.getByRole('button', { name: 'Send' })).toBeDisabled();
	await user.type(
		field,
		'Which projects?{Shift>}{Enter}{/Shift}Quote the minutes.',
	);
	await fireEvent.keyDown(field, { key: 'Enter', isComposing: true });
	await fireEvent.keyDown(field, { key: 'Enter', keyCode: 229 });
	expect(sent).toEqual([]);
	await user.keyboard('{Enter}');
	expect(await screen.findByRole('alert')).toHaveTextContent('Unavailable');
	expect(sent).toEqual(['Which projects?\nQuote the minutes.']);
	expect(field).toHaveFocus();
	expect(field).toHaveValue(sent[0]);
});

it('streams two conversations independently and cancels only the selected run', async () => {
	const target = { ...collection, id: 'switching-chats' };
	const started = { id: 'c2', title: 'Current research' };
	const startedView = { ...started, collection_id: target.id, transcript: [] };
	const start = Promise.withResolvers<ConversationView>();
	const channels = new Map<string, Channel<ChatEvent>>();
	const calls = vi.fn((cmd, args) => {
		if (cmd === 'load_conversation') {
			if ((args as { conversationId: string }).conversationId === started.id)
				return startedView;
			return {
				...conversations[0],
				collection_id: target.id,
				transcript: [
					item({ key: '0-0', kind: 'user_text', text: 'Earlier question' }),
				],
			};
		}
		if (cmd === 'start_chat') return start.promise;
		if (cmd === 'send_message') {
			const { conversationId, onEvent } = args as {
				conversationId: string;
				onEvent: Channel<ChatEvent>;
			};
			channels.set(conversationId, onEvent);
		}
	});
	mockIPC(calls);
	const data = {
		collections: [target],
		collection: target,
		conversations,
		provider: readyProvider,
		providerError: null,
		update: Promise.resolve(null),
		source: null,
		progress: undefined,
	};
	const { rerender } = renderPage(data);
	await screen.findByText('Earlier question');
	await fireEvent.click(
		screen.getByRole('button', { name: 'New conversation' }),
	);
	const log = screen.getByRole('log');
	const prompt = () =>
		screen.getByRole('textbox', { name: 'Ask about your files' });
	const cancel = () => screen.getByRole('button', { name: 'Stop' });
	await fireEvent.input(prompt(), { target: { value: 'A new question' } });
	await fireEvent.click(screen.getByRole('button', { name: 'Send' }));
	expect(cancel()).toBeDisabled();
	await fireEvent.click(
		screen.getByRole('button', { name: 'New conversation' }),
	);
	expect(prompt()).toHaveAttribute('readonly');
	await act(async () => start.resolve(startedView));
	await waitFor(() => expect(cancel()).toBeEnabled());
	await rerender({
		data: { ...data, conversations: [started, ...conversations] },
	});
	expect(screen.getByRole('log')).toBe(log);

	await fireEvent.click(screen.getByRole('button', { name: 'Local history' }));
	expect(await screen.findByText('Earlier question')).toBeVisible();
	expect(prompt()).toBeEnabled();
	await fireEvent.input(prompt(), { target: { value: 'Follow up' } });
	await fireEvent.click(screen.getByRole('button', { name: 'Send' }));
	const first = channels.get(started.id)!;
	const second = channels.get(conversations[0].id)!;
	const reply = (text: string) =>
		item({ key: '1-0', kind: 'assistant_text', text });
	await act(() => {
		first.onmessage({
			type: 'item_upserted',
			item: { ...reply('First answer'), provisional: true, streaming: true },
		});
		second.onmessage({
			type: 'item_upserted',
			item: { ...reply('Second answer'), provisional: true, streaming: true },
		});
	});
	expect(await screen.findByText('Second answer')).toBeVisible();
	expect(screen.queryByText('First answer')).not.toBeInTheDocument();

	expect(screen.getAllByLabelText('Running')).toHaveLength(2);
	const runningChat = screen.getByRole('button', {
		name: `Running ${started.title}`,
	});
	await fireEvent.click(runningChat);
	await waitFor(() => expect(cancel()).toBeEnabled());
	expect(screen.getByText('First answer')).toBeVisible();
	await act(() =>
		second.onmessage({ type: 'run_finished', items: [reply('Final answer')] }),
	);
	expect(screen.queryByText('Final answer')).not.toBeInTheDocument();
	expect(runningChat).toContainElement(screen.getByLabelText('Running'));
	expect(prompt()).toHaveAttribute('readonly');
	expect(prompt()).toHaveValue('');
	await fireEvent.click(cancel());
	expect(calls).toHaveBeenCalledWith('cancel_generation', {
		conversationId: started.id,
	});
	await act(() => first.onmessage({ type: 'run_finished', items: [] }));
	expect(screen.queryByText('First answer')).not.toBeInTheDocument();
	expect(screen.queryByLabelText('Running')).not.toBeInTheDocument();
	expect(prompt()).not.toHaveAttribute('readonly');
	expect(prompt()).toHaveValue('A new question');
	expect(prompt()).toHaveFocus();
});

it('leaves routine search updates to the import bar but still warns about incomplete search', async () => {
	mockIPC(() => null, { shouldMockEvents: true });
	await registerListeners();
	const target = { ...collection, id: 'importing' };
	const progress = importing(target.id);
	await emit('pipeline-progress', {
		...progress,
		search: searchCoverage({ evidence: 'updating' }),
	});
	renderPage({
		collections: [target],
		collection: target,
		conversations: [],
		provider: readyProvider,
		providerError: null,
		update: Promise.resolve(null),
		source: null,
		progress: undefined,
	});
	expect(
		await screen.findByRole('textbox', { name: 'Ask about your files' }),
	).toBeEnabled();
	expect(screen.queryByRole('status')).not.toBeInTheDocument();
	await act(() =>
		emit('pipeline-progress', {
			...progress,
			revision: 2,
			search: searchCoverage({ evidence: 'incomplete' }),
		}),
	);
	expect(screen.getByRole('status')).toHaveTextContent(
		'Search results may be incomplete or out of date.',
	);
});

it('distinguishes sync, incomplete search, and partial text without blocking conversation', async () => {
	mockIPC(() => null, { shouldMockEvents: true });
	await registerListeners();
	const target = { ...collection, id: 'coverage', file_count: 0 };
	const progress = pipelineProgress(target.id, {
		search: searchCoverage({
			catalog: 'checking',
			evidence: 'checking',
			unnamed: 1,
			waiting: 2,
			partial: 3,
		}),
	});
	await emit('pipeline-progress', progress);
	renderPage({
		collections: [target],
		collection: target,
		conversations: [],
		provider: readyProvider,
		providerError: null,
		update: Promise.resolve(null),
		source: null,
		progress: undefined,
	});

	expect(
		await screen.findByRole('textbox', { name: 'Ask about your files' }),
	).toBeEnabled();
	const notice = screen.getByRole('status');
	expect(notice).toHaveTextContent(
		'Checking file search… Results aren’t ready yet.',
	);

	await act(() =>
		emit('pipeline-progress', {
			...progress,
			revision: 2,
			search: { ...progress.search, catalog: 'updating', evidence: 'updating' },
		}),
	);
	expect(notice).toHaveTextContent(
		'Updating file search… Results may be incomplete.',
	);
	expect(notice).toHaveTextContent('Waiting for filenames to sync for 1 file.');
	expect(notice).toHaveTextContent(
		'Text for 2 files isn’t available on this device yet.',
	);
	expect(notice).toHaveTextContent(
		'Only part of the text is searchable for 3 files.',
	);

	await act(() =>
		emit('pipeline-progress', {
			...progress,
			revision: 3,
			search: searchCoverage({ evidence: 'incomplete', partial: 1 }),
		}),
	);
	expect(notice).toHaveTextContent(
		'Search results may be incomplete or out of date.',
	);
	expect(notice).toHaveTextContent(
		'Only part of the text is searchable for 1 file.',
	);
	expect(notice).not.toHaveTextContent('Waiting for filenames');

	await act(() =>
		emit('pipeline-progress', {
			...progress,
			revision: 4,
			search: searchCoverage(),
		}),
	);
	expect(screen.queryByRole('status')).not.toBeInTheDocument();
});

function item(
	fields: Pick<TranscriptItem, 'key' | 'kind' | 'text'> &
		Partial<TranscriptItem>,
): TranscriptItem {
	return {
		name: '',
		provisional: false,
		is_error: false,
		streaming: false,
		activity: null,
		answer_citations: [],
		...fields,
	};
}

function range(prefix: string, word: string) {
	const utf8 = new TextEncoder();
	return {
		start_byte: utf8.encode(prefix).length,
		end_byte: utf8.encode(prefix + word).length,
	};
}

function extraction(
	markdown: string,
	overrides: Partial<FileExtraction> = {},
): FileExtraction {
	return {
		file_id: 'doc-1',
		file: {
			name: 'Report',
			membership: { state: 'active' },
			imported_by: 'Reporter',
			imported_at: '2024-01-15T10:30:00Z',
		},
		revision: 'retained-root',
		current_revision: 'current-root',
		created_at: '2024-01-16T10:30:00Z',
		diagnostics: {},
		figures: [],
		markdown,
		...overrides,
	};
}

async function openResearch(collectionId: string, query = '') {
	const workspace = `/collections/${collectionId}/research`;
	const currentCollection = { ...collection, id: collectionId };
	const layout = await researchLayoutLoad({
		params: { collectionId },
		depends: vi.fn(),
	} as unknown as Parameters<typeof researchLayoutLoad>[0]);
	function loadAt(href: string) {
		const data = researchLoad({
			params: { collectionId },
			url: new URL(href, 'http://localhost'),
		} as unknown as Parameters<typeof researchLoad>[0]);
		return {
			...layout,
			...data,
			collection: currentCollection,
			collections: [currentCollection],
			provider: readyProvider,
			providerError: null,
			update: Promise.resolve(null),
			progress: undefined,
		};
	}
	let href = workspace + query;
	const rendered = renderPage(loadAt(href));
	vi.mocked(goto).mockImplementation(async (destination) => {
		if (href !== String(destination)) {
			href = String(destination);
			// Like Kit, apply navigation after the current render, not inside it.
			const data = loadAt(href);
			await Promise.resolve();
			await rendered.rerender({ data });
		}
	});
	return { workspace };
}

function mockResearchIPC(
	handler: (cmd: string, args: unknown) => unknown,
	transcript: TranscriptItem[] = [],
) {
	const calls = vi.fn((cmd, args) => {
		if (cmd === 'list_conversations') return conversations;
		if (cmd === 'load_conversation') {
			return {
				...conversations[0],
				collection_id: (args as { collectionId: string }).collectionId,
				transcript,
			};
		}
		return handler(cmd, args);
	});
	mockIPC(calls);
	return calls;
}

// jsdom supplies neither layout nor observers. Deliver notifications at the
// webview boundary while keeping all preview behavior and IPC real to the test.
function mockFigureViewport() {
	const intersections = new Map<Element, IntersectionObserverCallback>();
	const sizes = new Map<Element, ResizeObserverCallback>();
	vi.stubGlobal(
		'IntersectionObserver',
		class {
			constructor(private readonly notify: IntersectionObserverCallback) {}
			observe(node: Element) {
				intersections.set(node, this.notify);
			}
			unobserve(node: Element) {
				intersections.delete(node);
			}
			disconnect() {
				intersections.clear();
			}
		},
	);
	vi.stubGlobal(
		'ResizeObserver',
		class {
			constructor(private readonly notify: ResizeObserverCallback) {}
			observe(node: Element) {
				sizes.set(node, this.notify);
			}
			disconnect() {
				sizes.clear();
			}
		},
	);
	vi.stubGlobal(
		'URL',
		class extends URL {
			static createObjectURL() {
				return 'blob:retained-figure';
			}
			static revokeObjectURL() {}
		},
	);
	return {
		show(image: HTMLElement) {
			intersections.get(image)?.(
				[
					{
						target: image,
						isIntersecting: true,
					} as unknown as IntersectionObserverEntry,
				],
				{} as IntersectionObserver,
			);
		},
		resize(article: HTMLElement) {
			sizes.get(article)?.([], {} as ResizeObserver);
		},
	};
}

function previewGeometry(contentTop: (element: Element) => number) {
	const browserRect = Element.prototype.getBoundingClientRect;
	vi.spyOn(Element.prototype, 'getBoundingClientRect').mockImplementation(
		function (this: Element) {
			const viewport = this.closest('[aria-label="Source content"]');
			if (this === viewport) return new DOMRect(0, 50, 350, 450);
			if (viewport)
				return new DOMRect(
					0,
					50 + contentTop(this) - viewport.scrollTop,
					60,
					16,
				);
			return browserRect.call(this);
		},
	);
	vi.spyOn(Element.prototype, 'clientHeight', 'get').mockReturnValue(450);
}

describe('Research source preview', () => {
	it('opens a whole-document citation beside the chat without highlighting a passage', async () => {
		mockFigureViewport();
		const collectionId = 'whole-document';
		const citation = {
			collection_id: collectionId,
			file_id: 'doc-1',
			file_name: 'Report',
		};
		const calls = mockResearchIPC(
			(cmd) => {
				if (cmd === 'get_file_extraction')
					return extraction('The full report.', { revision: 'current-root' });
			},
			[
				item({
					key: '1-0',
					kind: 'assistant_text',
					text: 'See the report [@7].',
					answer_citations: [['[@7]', { citation }]],
				}),
			],
		);
		await openResearch(collectionId);
		const link = await screen.findByRole('link', { name: '[1]' });
		await fireEvent.click(link);
		const preview = await screen.findByRole('complementary', {
			name: 'Source preview',
		});
		const article = await within(preview).findByRole('article');
		expect(article).toHaveTextContent('The full report.');
		expect(article.querySelector('mark')).toBeNull();
		expect(link).toBeVisible();
		expect(calls).toHaveBeenCalledWith('get_file_extraction', {
			collectionId,
			fileId: 'doc-1',
			revision: null,
			ranges: [],
		});
	});

	it('keeps chat in place, highlights the selected citation’s exact range and closes back to its trigger', async () => {
		mockFigureViewport();
		const collectionId = 'with-citations';
		const markdown =
			'Outside the quote.\n\nCafé, 東京, then café again.\n\nThe full ending.';
		const firstRange = range('', 'Outside');
		const evidence = '東京, then café';
		const selected = range('Outside the quote.\n\nCafé, ', evidence);
		const source = {
			collection_id: collectionId,
			file_id: 'doc-1',
			file_name: 'Report',
			revision: 'retained-root',
		};
		const first = Promise.withResolvers<FileExtraction>();
		const next = Promise.withResolvers<FileExtraction>();
		const calls = mockResearchIPC(
			(cmd, args) => {
				if (cmd === 'get_file_extraction') {
					return (args as { ranges: (typeof selected)[] }).ranges[0]
						.start_byte === 0
						? first.promise
						: next.promise;
				}
			},
			[
				item({
					key: '1-0',
					kind: 'assistant_text',
					text: '[@1#2] and [@1#3]. [External link](https://example.test/)',
					answer_citations: [
						[
							'[@1#2]',
							{ citation: { ...source, ...firstRange }, text: 'Outside' },
						],
						[
							'[@1#3]',
							{ citation: { ...source, ...selected }, text: evidence },
						],
					],
				}),
			],
		);
		const { workspace } = await openResearch(collectionId);
		const history = await screen.findByRole('button', {
			name: 'Local history',
		});
		expect(history).toHaveAttribute('aria-current', 'true');
		const outside = await screen.findByRole('link', { name: '[1]' });
		const selectedLink = screen.getByRole('link', { name: '[2]' });
		const external = screen.getByRole('link', { name: 'External link' });
		const log = screen.getByRole('log');
		const prompt = screen.getByRole('textbox', {
			name: 'Ask about your files',
		});
		log.scrollTop = 321;
		await fireEvent.input(prompt, { target: { value: 'A pending question' } });

		// Suppress jsdom's unsupported navigation only after the app sees the click.
		document.addEventListener('click', (event) => event.preventDefault(), {
			once: true,
		});
		await fireEvent.click(selectedLink, { ctrlKey: true });
		expect(goto).not.toHaveBeenCalled();
		expect(selectedLink.getAttribute('href')).toContain(workspace + '?');
		document.addEventListener('click', (event) => event.preventDefault(), {
			once: true,
		});
		await fireEvent.click(external);
		expect(goto).not.toHaveBeenCalled();
		expect(external).toHaveAttribute('target', '_blank');

		await fireEvent.click(outside);
		expect(history).not.toBeVisible();
		expect(
			screen.queryByRole('button', { name: 'New conversation' }),
		).not.toBeInTheDocument();
		expect(
			await screen.findByRole('status', { name: 'Loading source' }),
		).toBeVisible();
		expect(prompt).toHaveValue('A pending question');
		expect(log.scrollTop).toBe(321);
		await fireEvent.click(selectedLink);
		const expectedReads = [
			{
				collectionId,
				fileId: 'doc-1',
				revision: 'retained-root',
				ranges: [firstRange],
			},
			{
				collectionId,
				fileId: 'doc-1',
				revision: 'retained-root',
				ranges: [selected],
			},
		];
		expect(
			calls.mock.calls
				.filter(([cmd]) => cmd === 'get_file_extraction')
				.map(([, args]) => args),
		).toEqual(expectedReads);
		next.resolve(extraction(markdown));
		const preview = screen.getByRole('complementary', {
			name: 'Source preview',
		});
		const article = await within(preview).findByRole('article');
		const heading = within(preview).getByRole('heading', { name: 'Report' });
		expect(heading).toBeVisible();
		expect(
			within(heading).getByRole('link', { name: 'Report' }),
		).toHaveAttribute(
			'href',
			`/collections/${collectionId}/files/doc-1?rev=retained-root`,
		);
		expect(
			within(preview).queryByText('Source preview'),
		).not.toBeInTheDocument();
		expect(history).not.toBeVisible();
		expect(article).toHaveTextContent('Outside the quote.');
		expect(article).toHaveTextContent('The full ending.');
		expect(
			[...article.querySelectorAll('mark')].map((mark) => mark.textContent),
		).toEqual([evidence]);
		expect(
			within(preview).queryByRole('button', { name: /original/i }),
		).not.toBeInTheDocument();
		await act(async () => first.resolve(extraction('A superseded read.')));
		expect(article).toBeInTheDocument();
		expect(screen.queryByText('A superseded read.')).not.toBeInTheDocument();

		await fireEvent.click(
			within(preview).getByRole('button', { name: 'Close source preview' }),
		);
		await waitFor(() => expect(preview).not.toBeInTheDocument());
		expect(goto).toHaveBeenLastCalledWith(workspace, {
			replace: true,
			reset: false,
		});
		expect(selectedLink).toHaveFocus();
		expect(history).toBeVisible();
		expect(history).toHaveAttribute('aria-current', 'true');
		expect(screen.getByRole('log')).toBe(log);
		expect(log.scrollTop).toBe(321);
		expect(prompt).toHaveValue('A pending question');
	});

	it('dismisses the previous conversation’s source when a pending history selection finishes', async () => {
		const collectionId = 'pending-history';
		const other = { id: 'c2', title: 'Another conversation' };
		const pending = Promise.withResolvers<ConversationView>();
		const source = Promise.withResolvers<FileExtraction>();
		mockIPC((cmd, args) => {
			if (cmd === 'list_conversations') return [...conversations, other];
			if (cmd === 'get_file_extraction') return source.promise;
			if (cmd === 'load_conversation') {
				if ((args as { conversationId: string }).conversationId === other.id)
					return pending.promise;
				return {
					...conversations[0],
					collection_id: collectionId,
					transcript: [
						item({
							key: '0-0',
							kind: 'tool_call',
							name: 'read_document',
							text: JSON.stringify({ document: 'doc-1' }),
						}),
						item({
							key: '0-1',
							kind: 'tool_result',
							name: 'read_document',
							text: '',
							activity: {
								kind: 'read',
								passage: {
									citation: {
										collection_id: collectionId,
										file_id: 'doc-1',
										file_name: 'Report',
										revision: 'retained-root',
										...range('', 'Report'),
									},
									segments: [{ text: 'Report', highlight: false }],
								},
							},
						}),
					],
				};
			}
		});
		const { workspace } = await openResearch(collectionId);
		const link = await screen.findByRole('link', { name: 'Read Report' });
		await fireEvent.click(screen.getByRole('button', { name: other.title }));
		await fireEvent.click(link);
		expect(
			await screen.findByRole('status', { name: 'Loading source' }),
		).toBeVisible();
		await act(async () =>
			pending.resolve({
				...other,
				collection_id: collectionId,
				transcript: [
					item({ key: '0-0', kind: 'user_text', text: 'Another question' }),
				],
			}),
		);
		expect(await screen.findByText('Another question')).toBeVisible();
		expect(
			await screen.findByRole('button', { name: other.title }),
		).toHaveAttribute('aria-current', 'true');
		expect(goto).toHaveBeenLastCalledWith(workspace, {
			replace: true,
			reset: false,
		});
		await act(async () => source.resolve(extraction('Report')));
		expect(
			screen.queryByRole('complementary', { name: 'Source preview' }),
		).not.toBeInTheDocument();
	});

	it('reports a retained extraction read failure in the pane without starting another read', async () => {
		const calls = mockResearchIPC(
			(cmd) => {
				if (cmd === 'get_file_extraction')
					throw { code: 'internal', message: 'could not read retained bytes' };
			},
			[item({ key: '0-0', kind: 'user_text', text: 'Earlier question' })],
		);
		await openResearch(
			'source-read-error',
			'?source=doc-1&rev=retained-root&start=0&end=3',
		);
		expect(await screen.findByRole('alert')).toHaveTextContent(
			'Failed to open source: could not read retained bytes',
		);
		expect(await screen.findByText('Earlier question')).toBeVisible();
		expect(
			screen.queryByRole('button', { name: 'Local history' }),
		).not.toBeInTheDocument();
		expect(
			calls.mock.calls.filter(([cmd]) => cmd.startsWith('get_file')),
		).toEqual([
			[
				'get_file_extraction',
				{
					collectionId: 'source-read-error',
					fileId: 'doc-1',
					revision: 'retained-root',
					ranges: [{ start_byte: 0, end_byte: 3 }],
				},
			],
		]);
		await fireEvent.click(
			screen.getByRole('button', { name: 'Close source preview' }),
		);
		expect(screen.getByRole('log')).toHaveFocus();
		expect(screen.getByRole('button', { name: 'Local history' })).toBeVisible();
	});

	it('holds the initial quote during lazy image growth until the preview is scrolled', async () => {
		const viewport = mockFigureViewport();
		const prefix = '![Above the quote](image_0.png)\n\n';
		const citation = range(prefix, 'The cited sentence');
		const calls = mockResearchIPC((cmd) => {
			if (cmd === 'get_file_extraction')
				return extraction(prefix + 'The cited sentence has context.', {
					figures: [{ occurrence: 0, href: 'image_0.png', mime: 'image/png' }],
				});
			if (cmd === 'get_file_figure') return new Uint8Array([0]).buffer;
		});
		let growth = 0;
		previewGeometry((element) =>
			element.tagName === 'MARK' ? 600 + growth : 0,
		);
		const scrollIntoView = vi.spyOn(Element.prototype, 'scrollIntoView');
		await openResearch(
			'stable-landing',
			`?source=doc-1&rev=retained-root&start=${citation.start_byte}&end=${citation.end_byte}`,
		);
		const scrollport = screen.getByRole('region', { name: 'Source content' });
		const log = await screen.findByRole('log');
		log.scrollTop = 123;
		const article = await within(scrollport).findByRole('article');
		const mark = within(article).getByText('The cited sentence');
		expect(mark.getBoundingClientRect().top).toBe(200);
		await fireEvent.scroll(scrollport); // delivery of the reader's initial scroll
		const image = within(article).getByRole('img', { name: 'Above the quote' });
		expect(image).not.toHaveAttribute('src');
		viewport.show(image);
		await waitFor(() =>
			expect(image).toHaveAttribute('src', 'blob:retained-figure'),
		);
		expect(calls).toHaveBeenCalledWith('get_file_figure', {
			collectionId: 'stable-landing',
			fileId: 'doc-1',
			revision: 'retained-root',
			occurrence: 0,
		});
		growth += 280;
		viewport.resize(article);
		expect(mark.getBoundingClientRect().top).toBe(200);
		expect(scrollport.scrollTop).toBe(730);
		expect(log.scrollTop).toBe(123);
		expect(scrollIntoView).not.toHaveBeenCalled();

		scrollport.scrollTop += 30;
		await fireEvent.scroll(scrollport);
		growth += 80;
		viewport.resize(article);
		expect(scrollport.scrollTop).toBe(760);
		expect(mark.getBoundingClientRect().top).toBe(250);
	});

	it('highlights the cited image in the retained extraction without selecting a nearby image', async () => {
		const viewport = mockFigureViewport();
		previewGeometry((element) =>
			element.matches('mark, img[alt=Second]') ? 700 : 20,
		);
		const collectionId = 'with-figure';
		const prefix = '![First](image_1.png)\n\n';
		const text = '![Second](diagram)';
		const selected = range(prefix, text);
		const figure = {
			collection_id: collectionId,
			file_id: 'doc-1',
			revision: 'retained-root',
			occurrence: 1,
		};
		const calls = mockResearchIPC(
			(cmd) => {
				if (cmd === 'get_file_extraction')
					return extraction(prefix + text, {
						figures: ['image_1.png', 'diagram'].map((href, occurrence) => ({
							href,
							occurrence,
							mime: 'image/png',
						})),
					});
				if (cmd === 'get_file_figure') return new Uint8Array([0]).buffer;
			},
			[
				item({
					key: '0-0',
					kind: 'tool_call',
					name: 'view_image',
					text: JSON.stringify({ image: '1#2' }),
				}),
				item({
					key: '0-1',
					kind: 'tool_result',
					name: 'view_image',
					text: '',
					activity: { kind: 'figure', figure, image_supplied: true },
				}),
				item({
					key: '1-0',
					kind: 'assistant_text',
					text: 'The second diagram. [@1#2]',
					answer_citations: [
						[
							'[@1#2]',
							{
								citation: {
									collection_id: collectionId,
									file_id: figure.file_id,
									revision: figure.revision,
									file_name: 'Report',
									...selected,
								},
								text,
							},
						],
					],
				}),
			],
		);
		await openResearch(collectionId);
		const marker = await screen.findByRole('link', { name: '[1]' });
		const step = screen.getByRole('link', { name: 'Viewed image 2' });
		expect(step).toHaveAttribute('href', expect.stringContaining('&figure=1'));
		await fireEvent.click(marker);
		const pane = screen.getByRole('complementary', { name: 'Source preview' });
		const target = await within(pane).findByRole('img', { name: 'Second' });
		expect(target.closest('mark')).toHaveAttribute('data-first-citation');
		expect(
			within(pane).getByRole('img', { name: 'First' }).closest('mark'),
		).toBeNull();
		expect(target.getBoundingClientRect().top).toBe(200);
		viewport.show(target);
		await waitFor(() =>
			expect(target).toHaveAttribute('src', 'blob:retained-figure'),
		);
		expect(calls).toHaveBeenCalledWith('get_file_extraction', {
			collectionId,
			fileId: 'doc-1',
			revision: 'retained-root',
			ranges: [selected],
		});
		expect(
			calls.mock.calls.filter(([cmd]) => cmd === 'get_file_figure'),
		).toEqual([
			[
				'get_file_figure',
				{
					collectionId,
					fileId: 'doc-1',
					revision: 'retained-root',
					occurrence: 1,
				},
			],
		]);
		await fireEvent.click(
			within(pane).getByRole('button', { name: 'Close source preview' }),
		);
		await waitFor(() => expect(marker).toHaveFocus());
	});
});
