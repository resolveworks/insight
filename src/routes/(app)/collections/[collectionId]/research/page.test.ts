import { describe, it, expect, beforeAll, beforeEach, vi } from 'vitest';
import { render, screen } from '@testing-library/svelte';
import { invalidate } from '$app/navigation';
import { mockIPC } from '@tauri-apps/api/mocks';
import { page } from '$app/state';
import { load as rootLoad } from '../../../../+layout';
import { load as collectionsLoad } from '../../+layout';
import { load as collectionLoad } from '../+layout';
import { flushPipelineRefreshes } from '#lib/invalidation.js';
import type { ImportProgress, PipelineProgress } from '#lib/types/documents.js';
import { load as researchLoad } from './+page';
import type { PageProps } from './$types';

type EventListener = (event: { payload: PipelineProgress }) => void;
const listeners = new Map<string, EventListener>();

vi.mock('@tauri-apps/api/event', () => ({
	listen: vi.fn(async (name: string, cb: EventListener) => {
		listeners.set(name, cb);
		return () => listeners.delete(name);
	}),
}));

const collection = {
	id: 'col1',
	name: 'Climate Research',
	document_count: 2,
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
					{
						key: '0-0',
						kind: 'user_text',
						name: '',
						text: 'Earlier question',
						provisional: false,
						is_error: false,
						streaming: false,
					},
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

		const data = (await researchLoad({
			params: { collectionId: 'col1' },
			depends,
		} as unknown as Parameters<typeof researchLoad>[0])) as {
			conversations: typeof conversations;
		};

		expect(depends).toHaveBeenCalledWith('app:conversations:col1');
		expect(data.conversations).toEqual(conversations);
	});
});

describe('Pending collection research workspace', () => {
	it('names the collection after its id in the empty state', () => {
		const pending = {
			...collection,
			id: 'pending1',
			name: null,
			document_count: 0,
		};
		renderPage({
			collections: [pending],
			collection: pending,
			searchReady: false,
			conversations: [],
			provider,
			providerError: null,
			progress: undefined,
		});

		expect(
			screen.getByText('No documents in Shared collection pending1'),
		).toBeInTheDocument();
	});
});

describe('Research workspace without a chat provider', () => {
	it('keeps the local conversation sidebar available beside the Settings link', async () => {
		renderPage({
			collections: [collection],
			collection,
			searchReady: true,
			conversations,
			provider,
			providerError: null,
			progress: undefined,
		});

		expect(screen.getByText('Local history')).toBeInTheDocument();
		expect(
			screen.getByRole('button', { name: 'New Chat' }),
		).toBeInTheDocument();
		expect(await screen.findByText('Earlier question')).toBeInTheDocument();
		expect(
			await screen.findByRole('link', { name: 'Open Settings' }),
		).toHaveAttribute('href', '/settings');
		expect(
			screen.queryByPlaceholderText('Ask about your documents...'),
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
			if (cmd === 'get_documents') return [];
			if (cmd === 'list_providers') return [];
		});
		const depends = vi.fn();
		const data = (await rootLoad({
			depends,
		} as unknown as Parameters<typeof rootLoad>[0])) as PageProps['data'];
		renderPage({
			...data,
			collection,
			searchReady: true,
			conversations: [],
		});

		expect(
			await screen.findByRole('link', { name: 'Open Settings' }),
		).toHaveAttribute('href', '/settings');
		expect(
			screen.queryByPlaceholderText('Ask about your documents...'),
		).not.toBeInTheDocument();
	});
});

it('keeps Research disabled after publication and enables it on the first search-ready refresh', async () => {
	const published = { ...collection, id: 'early', document_count: 1 };
	let searchReady = false;
	const activity: ImportProgress = {
		id: 1,
		total: 500,
		done: 0,
		active: true,
		searchable: false,
		failed_to_import: 0,
		failed_to_index: 0,
		reading: null,
	};
	let progress: PipelineProgress = {
		collection_id: published.id,
		revision: 1,
		active: true,
		import: activity,
	};
	mockIPC((cmd) => {
		if (cmd === 'get_collections') return [published];
		if (cmd === 'get_collection_search_readiness') return searchReady;
		if (cmd === 'get_pipeline_progress') return [progress];
	});

	async function loadData(): Promise<PageProps['data']> {
		const depends = vi.fn();
		const collections = (await collectionsLoad({
			depends,
		} as unknown as Parameters<typeof collectionsLoad>[0])) as Pick<
			PageProps['data'],
			'collections'
		>;
		const overview = (await collectionLoad({
			params: { collectionId: published.id },
			depends,
			parent: async () => collections,
		} as unknown as Parameters<typeof collectionLoad>[0])) as Pick<
			PageProps['data'],
			'collection' | 'progress' | 'searchReady'
		>;
		return {
			...collections,
			...overview,
			conversations: [],
			provider: {
				current: null,
				status: { family: 'openai', model: 'gpt-4.1', error: null },
			},
			providerError: null,
		};
	}

	const { rerender } = renderPage(await loadData());
	flushPipelineRefreshes();
	expect(
		await screen.findByPlaceholderText('No documents available for search'),
	).toBeDisabled();
	progress = {
		...progress,
		revision: 2,
		active: false,
		import: { ...activity, done: 1, active: false, failed_to_index: 1 },
	};
	await rerender({ data: await loadData() });
	expect(
		screen.getByPlaceholderText('No documents available for search'),
	).toBeDisabled();

	// Simulate SvelteKit applying the collection invalidation by re-running the route reads.
	vi.mocked(invalidate).mockImplementation(async (key) => {
		if (key === 'app:collection:early')
			await rerender({ data: await loadData() });
	});
	searchReady = true;
	progress = {
		...progress,
		revision: 3,
		active: true,
		import: { ...activity, id: 2, done: 1, searchable: true },
	};
	listeners.get('pipeline-progress')!({ payload: progress });

	expect(
		await screen.findByPlaceholderText('Ask about your documents...'),
	).toBeEnabled();
	expect(invalidate).toHaveBeenCalledWith('app:collections');
	expect(invalidate).toHaveBeenCalledWith('app:collection:early');

	// A subsequent import starts with no milestone yet, but does not erase the existing result.
	progress = { ...progress, revision: 4, import: { ...activity, id: 3 } };
	await rerender({ data: await loadData() });
	expect(
		screen.getByPlaceholderText('Ask about your documents...'),
	).toBeEnabled();
	vi.mocked(invalidate).mockReset();
});
