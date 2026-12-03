import { describe, it, expect, beforeEach, vi } from 'vitest';
import {
	render,
	screen,
	fireEvent,
	waitFor,
	within,
} from '@testing-library/svelte';
import { mockIPC } from '@tauri-apps/api/mocks';
import { open } from '@tauri-apps/plugin-dialog';
import { goto, invalidate } from '$app/navigation';
import { page } from '$app/state';
import {
	flushPipelineRefreshes,
	observePipelineProgress,
} from '#lib/invalidation.js';
import Page from './+page.svelte';
import { load } from './+page';
import type { PageProps } from './$types';
import type {
	Collection,
	DocumentSummary,
	ImportCapabilities,
	PipelineProgress,
} from '#lib/types/documents.js';

vi.mock('@tauri-apps/plugin-dialog', () => ({
	open: vi.fn(),
}));

const collection: Collection = {
	id: 'col1',
	name: 'Climate Research',
	document_count: 1,
};

const providerStatus = { family: null, model: null, error: null };

const capabilities: ImportCapabilities = {
	extensions: ['pdf', 'docx', 'png', 'jpg'],
};

function summary(overrides: Partial<DocumentSummary> = {}): DocumentSummary {
	return {
		id: 'doc1',
		name: 'report.pdf',
		membership: { state: 'active' },
		imported_by: 'a1b2c3d4e5f6',
		imported_at: '2024-01-15T10:30:00Z',
		status: {
			status: 'ready',
			mime: 'application/pdf',
		},
		partially_indexed: false,
		...overrides,
	};
}

const trashed = summary({
	id: 'doc2',
	name: 'archived.pdf',
	membership: {
		state: 'trashed',
		by: 'a1b2c3d4e5f6a7b8',
		at: '2024-02-20T14:45:00Z',
	},
	status: { status: 'waiting_for_content' },
});

beforeEach(() => {
	vi.mocked(open).mockReset();
});

function pageData(
	overrides: Partial<PageProps['data']> = {},
): PageProps['data'] {
	const documents = overrides.documents ?? [summary()];
	return {
		collections: [collection],
		collection,
		provider: { current: null, status: providerStatus },
		providerError: null,
		progress: undefined,
		searchReady: true,
		view: 'active',
		page: 1,
		pageSize: 25,
		total: documents.length,
		documents,
		capabilities,
		...overrides,
	};
}

function renderPage(overrides: Partial<PageProps['data']> = {}) {
	const data = pageData(overrides);
	render(Page, {
		props: {
			params: { collectionId: data.collection.id },
			data,
		},
	});
	return data;
}

function loadPage(url = 'http://localhost/collections/col1/documents') {
	const depends = vi.fn();
	return load({
		params: { collectionId: 'col1' },
		url: new URL(url),
		depends,
	} as unknown as Parameters<typeof load>[0]);
}

it('shows an openable document when first-result invalidation refreshes the listing', async () => {
	const current = { ...collection, id: 'early-docs', document_count: 0 };
	let documents: DocumentSummary[] = [];
	mockIPC((cmd) => {
		if (cmd === 'get_documents') return { total: documents.length, documents };
		if (cmd === 'get_import_capabilities') return capabilities;
	});
	const dependencies = new Set<string>();
	async function loadData() {
		const listing = (await load({
			params: { collectionId: current.id },
			url: new URL(`http://localhost/collections/${current.id}/documents`),
			depends: (key: string) => dependencies.add(key),
		} as unknown as Parameters<typeof load>[0])) as Pick<
			PageProps['data'],
			'view' | 'page' | 'pageSize' | 'total' | 'documents' | 'capabilities'
		>;
		return pageData({
			collections: [current],
			collection: current,
			...listing,
		});
	}

	const data = await loadData();
	const { rerender } = render(Page, {
		props: { data, params: { collectionId: current.id } },
	});
	expect(
		screen.queryByRole('link', { name: /report.pdf/ }),
	).not.toBeInTheDocument();
	flushPipelineRefreshes();
	vi.mocked(invalidate).mockImplementation(async (key) => {
		if (typeof key === 'string' && dependencies.has(key)) {
			await rerender({ data: await loadData() });
		}
	});

	documents = [summary()];
	const firstResult: PipelineProgress = {
		collection_id: current.id,
		revision: 1,
		active: true,
		import: {
			id: 1,
			total: 500,
			done: 1,
			active: true,
			searchable: true,
			failed_to_import: 0,
			failed_to_index: 0,
			reading: null,
		},
	};
	observePipelineProgress(firstResult);
	expect(
		await screen.findByRole('link', { name: /report.pdf/ }),
	).toHaveAttribute('href', '/collections/early-docs/documents/doc1');
	vi.mocked(invalidate).mockReset();
});

it('opens a document with its paginated collection list as the return destination', async () => {
	const listUrl = '/collections/col1/documents?view=all&page=2';
	page.url = new URL(listUrl, 'http://localhost');
	renderPage({ view: 'all', page: 2, total: 26 });
	await fireEvent.click(screen.getByRole('link', { name: /report.pdf/ }));
	expect(goto).toHaveBeenCalledWith('/collections/col1/documents/doc1', {
		state: { sourceOrigin: { label: 'Back to documents', href: listUrl } },
	});
});

describe('Collection documents load', () => {
	it('registers its dependency and reads one bounded active page', async () => {
		const invoked: Array<{ cmd: string; args: Record<string, unknown> }> = [];
		mockIPC((cmd, args) => {
			invoked.push({ cmd, args: (args ?? {}) as Record<string, unknown> });
			if (cmd === 'get_documents') return { total: 1, documents: [summary()] };
			if (cmd === 'get_import_capabilities') return capabilities;
		});

		const data = await loadPage();

		expect(invoked.map((call) => call.cmd).sort()).toEqual([
			'get_documents',
			'get_import_capabilities',
		]);
		expect(invoked.find((call) => call.cmd === 'get_documents')?.args).toEqual({
			collectionId: 'col1',
			includeTrashed: false,
			offset: 0,
			limit: 25,
		});
		expect(data).toEqual({
			view: 'active',
			page: 1,
			pageSize: 25,
			total: 1,
			documents: [summary()],
			capabilities,
		});
	});

	it('reads a later all-documents page with a bounded offset', async () => {
		const invoked: Array<{ cmd: string; args: Record<string, unknown> }> = [];
		mockIPC((cmd, args) => {
			invoked.push({ cmd, args: (args ?? {}) as Record<string, unknown> });
			if (cmd === 'get_documents') return { total: 60, documents: [trashed] };
			if (cmd === 'get_import_capabilities') return capabilities;
		});

		const data = await loadPage(
			'http://localhost/collections/col1/documents?view=all&page=3',
		);

		expect(invoked.find((call) => call.cmd === 'get_documents')?.args).toEqual({
			collectionId: 'col1',
			includeTrashed: true,
			offset: 50,
			limit: 25,
		});
		expect(data).toMatchObject({
			view: 'all',
			page: 3,
			pageSize: 25,
			total: 60,
		});
	});

	it('falls back to the first page when a page would overflow its offset', async () => {
		const invoked: Array<{ cmd: string; args: Record<string, unknown> }> = [];
		mockIPC((cmd, args) => {
			invoked.push({ cmd, args: (args ?? {}) as Record<string, unknown> });
			if (cmd === 'get_documents') return { total: 0, documents: [] };
			if (cmd === 'get_import_capabilities') return capabilities;
		});

		// The page number is a safe integer, but the byte offset it maps to is not.
		const data = await loadPage(
			'http://localhost/collections/col1/documents?page=360287970189700',
		);

		expect(invoked.find((call) => call.cmd === 'get_documents')?.args).toEqual({
			collectionId: 'col1',
			includeTrashed: false,
			offset: 0,
			limit: 25,
		});
		expect((data as { page: number }).page).toBe(1);
	});

	it('falls back to the first page for absent or invalid page input', async () => {
		mockIPC((cmd) => {
			if (cmd === 'get_documents') return { total: 0, documents: [] };
			if (cmd === 'get_import_capabilities') return capabilities;
		});

		const negative = (await loadPage(
			'http://localhost/collections/col1/documents?page=-4',
		)) as { page: number };
		const nonsense = (await loadPage(
			'http://localhost/collections/col1/documents?page=abc',
		)) as { page: number };

		expect(negative.page).toBe(1);
		expect(nonsense.page).toBe(1);
	});
});

describe('Collection documents page', () => {
	it('explains the empty collection and offers importing documents', () => {
		renderPage({
			documents: [],
			total: 0,
			collection: { ...collection, document_count: 0 },
		});

		expect(screen.getByText('No documents yet')).toBeInTheDocument();
		expect(
			screen.getByText(
				'Documents you import or that arrive from colleagues syncing this collection will appear here as they become available.',
			),
		).toBeInTheDocument();
		expect(
			screen.getByRole('button', { name: 'Add files' }),
		).toBeInTheDocument();
	});

	it('waits for a pending collection’s data without offering local import', () => {
		renderPage({
			documents: [],
			total: 0,
			collection: { ...collection, name: null, document_count: 0 },
		});

		expect(screen.getByText('Waiting for collection data')).toBeInTheDocument();
		expect(
			screen.getByText(
				'Documents will appear here after a peer syncs this collection.',
			),
		).toBeInTheDocument();
		expect(
			screen.queryByRole('button', { name: 'Add files' }),
		).not.toBeInTheDocument();
		expect(screen.queryByText('No documents yet')).not.toBeInTheDocument();
	});

	it('renders a pending collection’s synced documents normally', () => {
		renderPage({
			collection: { ...collection, name: null },
			documents: [summary()],
			total: 1,
		});

		expect(
			screen.getByRole('link', { name: /report\.pdf/ }),
		).toBeInTheDocument();
		expect(
			screen.getByRole('button', { name: 'Add files' }),
		).toBeInTheDocument();
		expect(
			screen.queryByText('Waiting for collection data'),
		).not.toBeInTheDocument();
	});

	it('shows a ready document with a labeled trash action', () => {
		renderPage();

		const link = screen.getByRole('link', { name: /report\.pdf/ });
		expect(link).toHaveAttribute('href', '/collections/col1/documents/doc1');
		expect(screen.getByText('Extracted')).toBeInTheDocument();
		expect(
			screen.getByRole('button', { name: 'Trash document' }),
		).toBeInTheDocument();
		expect(
			screen.queryByText('Partial search coverage'),
		).not.toBeInTheDocument();
	});

	it('renders a known document whose name and membership have not arrived', () => {
		renderPage({
			documents: [
				summary({
					id: 'doc9',
					name: null,
					membership: null,
					status: { status: 'waiting_for_content' },
					partially_indexed: null,
				}),
			],
			total: 1,
		});

		expect(screen.getByText('Document doc9')).toBeInTheDocument();
		expect(screen.getByText('Waiting for content')).toBeInTheDocument();
		expect(screen.queryByRole('link')).not.toBeInTheDocument();
		expect(
			screen.queryByRole('button', { name: 'Trash document' }),
		).not.toBeInTheDocument();
	});

	it('renders a document waiting for content without a processing action', () => {
		renderPage({
			documents: [summary({ status: { status: 'waiting_for_content' } })],
			total: 1,
		});

		expect(screen.getByText('Waiting for content')).toBeInTheDocument();
		expect(
			screen.queryByRole('button', { name: 'Process' }),
		).not.toBeInTheDocument();
	});

	it('explains that trashing is reversible and visible to peers', async () => {
		renderPage();

		await fireEvent.click(
			screen.getByRole('button', { name: 'Trash document' }),
		);

		const dialog = screen.getByRole('dialog', { name: 'Trash document' });
		expect(dialog).toHaveTextContent(
			'Everyone syncing this collection will stop seeing it in the active list and search.',
		);
		expect(dialog).toHaveTextContent('You can restore it from All.');
	});

	it('trashes a document through the command and then re-reads the collection', async () => {
		const invoked: unknown[] = [];
		mockIPC((cmd, args) => {
			if (cmd === 'trash_document') {
				invoked.push(args);
				return null;
			}
		});

		renderPage();
		await fireEvent.click(
			screen.getByRole('button', { name: 'Trash document' }),
		);
		await fireEvent.click(
			within(screen.getByRole('dialog')).getByRole('button', {
				name: 'Trash document',
			}),
		);

		await waitFor(() =>
			expect(invalidate).toHaveBeenCalledWith('app:collection:col1'),
		);
		expect(invalidate).toHaveBeenCalledWith('app:collections');
		expect(invoked).toEqual([{ collectionId: 'col1', documentId: 'doc1' }]);
	});

	it('shows trashed membership and restores it only through the command', async () => {
		const invoked: unknown[] = [];
		mockIPC((cmd, args) => {
			if (cmd === 'restore_document') {
				invoked.push(args);
				return null;
			}
		});

		renderPage({ view: 'all', documents: [trashed], total: 1 });

		expect(screen.getByText('archived.pdf')).toBeInTheDocument();
		expect(screen.getByText(/Deleted by a1b2c3d4…/)).toHaveTextContent(
			new Intl.DateTimeFormat(undefined, {
				dateStyle: 'medium',
				timeStyle: 'short',
			}).format(new Date('2024-02-20T14:45:00Z')),
		);
		expect(
			screen.queryByRole('link', { name: /archived\.pdf/ }),
		).not.toBeInTheDocument();

		await fireEvent.click(screen.getByRole('button', { name: 'Restore' }));
		await waitFor(() =>
			expect(invalidate).toHaveBeenCalledWith('app:collection:col1'),
		);
		expect(invoked).toEqual([{ collectionId: 'col1', documentId: 'doc2' }]);
	});

	it('explains that nothing is active and offers the all-documents view', async () => {
		renderPage({
			documents: [],
			total: 0,
			collection: { ...collection, document_count: 1 },
		});

		expect(screen.getByText('No active documents')).toBeInTheDocument();
		expect(
			screen.getByText(
				'Nothing is active in this collection right now. Documents in the trash appear under All.',
			),
		).toBeInTheDocument();

		await fireEvent.click(
			screen.getByRole('button', { name: 'View all documents' }),
		);
		expect(goto).toHaveBeenCalledWith(
			'/collections/col1/documents?view=all&page=1',
		);
	});

	it('keeps the all-documents view reachable when nothing is active', async () => {
		renderPage({
			documents: [],
			total: 0,
			// A collection whose documents are all trashed reports no visible members.
			collection: { ...collection, document_count: 0 },
		});

		await fireEvent.click(screen.getByRole('button', { name: 'All' }));
		expect(goto).toHaveBeenCalledWith(
			'/collections/col1/documents?view=all&page=1',
		);
	});

	it('keeps the all-documents view reachable without collection metadata', async () => {
		renderPage({
			documents: [],
			total: 0,
			collection: { ...collection, name: null, document_count: 0 },
		});

		await fireEvent.click(screen.getByRole('button', { name: 'All' }));
		expect(goto).toHaveBeenCalledWith(
			'/collections/col1/documents?view=all&page=1',
		);
	});

	it('resets to the first page when the membership filter changes', async () => {
		renderPage({
			documents: [summary()],
			total: 60,
			page: 3,
		});

		await fireEvent.click(screen.getByRole('button', { name: 'All' }));
		expect(goto).toHaveBeenCalledWith(
			'/collections/col1/documents?view=all&page=1',
		);

		await fireEvent.click(screen.getByRole('button', { name: 'Active' }));
		expect(goto).toHaveBeenCalledWith(
			'/collections/col1/documents?view=active&page=1',
		);
	});

	it('moves between bounded pages without accumulating a list', async () => {
		renderPage({
			documents: [summary()],
			total: 60,
			page: 2,
		});

		expect(screen.getByText('Page 2 of 3')).toBeInTheDocument();

		await fireEvent.click(screen.getByRole('button', { name: 'Next' }));
		expect(goto).toHaveBeenCalledWith(
			'/collections/col1/documents?view=active&page=3',
		);

		await fireEvent.click(screen.getByRole('button', { name: 'Previous' }));
		expect(goto).toHaveBeenCalledWith(
			'/collections/col1/documents?view=active&page=1',
		);
	});

	it('uses the extractor’s supported extensions in the file picker', async () => {
		vi.mocked(open).mockResolvedValue(null);

		renderPage();

		await fireEvent.click(screen.getByRole('button', { name: 'Add files' }));

		expect(open).toHaveBeenCalledWith({
			multiple: true,
			filters: [
				{
					name: 'Supported documents',
					extensions: capabilities.extensions,
				},
			],
		});
	});

	it('can add more files while the first import command is pending', async () => {
		const requests: Array<{ args: unknown; finish: () => void }> = [];
		vi.mocked(open)
			.mockResolvedValueOnce(['/tmp/report.pdf'])
			.mockResolvedValueOnce(['/tmp/new.pdf']);
		mockIPC((cmd, args) => {
			if (cmd === 'start_import') {
				return new Promise((resolve) =>
					requests.push({ args, finish: () => resolve({ failed: [] }) }),
				);
			}
		});

		renderPage();
		const addFiles = screen.getByRole('button', { name: 'Add files' });
		await fireEvent.click(addFiles);
		await waitFor(() => expect(requests).toHaveLength(1));
		expect(addFiles).toBeEnabled();
		await fireEvent.click(addFiles);
		await waitFor(() => expect(requests).toHaveLength(2));
		expect(requests[0].args).toEqual({
			paths: ['/tmp/report.pdf'],
			collectionId: 'col1',
		});
		expect(requests[1].args).toEqual({
			paths: ['/tmp/new.pdf'],
			collectionId: 'col1',
		});

		expect(invalidate).not.toHaveBeenCalled();
		requests[1].finish();
		await waitFor(() =>
			expect(invalidate).toHaveBeenCalledWith('app:collection:col1'),
		);
		expect(addFiles).toBeEnabled();
		expect(screen.queryByText('new.pdf')).not.toBeInTheDocument();
		requests[0].finish();
		await waitFor(() => expect(invalidate).toHaveBeenCalledTimes(4));
	});

	it('shows why an import could not be started', async () => {
		vi.mocked(open).mockResolvedValue(['/tmp/report.pdf']);
		mockIPC((cmd) => {
			if (cmd === 'start_import') throw new Error('disk full');
		});

		renderPage();
		await fireEvent.click(screen.getByRole('button', { name: 'Add files' }));

		expect(await screen.findByText('disk full')).toBeInTheDocument();
	});

	it('shows why a document action failed', async () => {
		mockIPC((cmd) => {
			if (cmd === 'trash_document') throw new Error('not writable');
		});

		renderPage();

		await fireEvent.click(
			screen.getByRole('button', { name: 'Trash document' }),
		);
		await fireEvent.click(
			within(screen.getByRole('dialog', { name: 'Trash document' })).getByRole(
				'button',
				{ name: 'Trash document' },
			),
		);

		expect(await screen.findByText('not writable')).toBeInTheDocument();
	});
});
