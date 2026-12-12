import { describe, it, expect, beforeEach, vi } from 'vitest';
import userEvent from '@testing-library/user-event';
import {
	act,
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
import { dataKeys } from '#lib/invalidation.js';
import Page from './+page.svelte';
import { load } from './+page';
import type { OcrSettings } from '#lib/types/ocr.js';
import type { PageProps } from './$types';
import type {
	Collection,
	DocumentSummary,
	ImportCapabilities,
	ImportFailure,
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

const failures: ImportFailure[] = [
	{ path: '/tmp/bad.pdf', message: 'invalid PDF' },
];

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
		view: 'active',
		query: '',
		page: 1,
		pageSize: 25,
		total: documents.length,
		documents,
		capabilities,
		failures: [],
		...overrides,
	};
}

function renderPage(overrides: Partial<PageProps['data']> = {}) {
	const data = pageData(overrides);
	return render(Page, {
		props: {
			params: { collectionId: data.collection.id },
			data,
		},
	});
}

function loadPage(
	url: string | URL = '/collections/col1/documents',
	depends = vi.fn(),
) {
	return load({
		params: { collectionId: 'col1' },
		url: new URL(url, 'http://localhost'),
		depends,
	} as unknown as Parameters<typeof load>[0]);
}

it('opens a document with the searched page as the return destination', async () => {
	const listUrl = '/collections/col1/documents?view=all&page=2&q=report';
	page.url = new URL(listUrl, 'http://localhost');
	renderPage({ view: 'all', query: 'report', page: 2, total: 26 });
	await fireEvent.click(screen.getByRole('link', { name: /report.pdf/ }));
	expect(goto).toHaveBeenCalledWith('/collections/col1/documents/doc1', {
		state: { documentListHref: listUrl },
	});
});

describe('Collection documents load', () => {
	it('registers both dependencies and reads one bounded active page with failures', async () => {
		const depends = vi.fn();
		const invoked: Array<{ cmd: string; args: Record<string, unknown> }> = [];
		mockIPC((cmd, args) => {
			invoked.push({ cmd, args: (args ?? {}) as Record<string, unknown> });
			if (cmd === 'get_documents') return { total: 1, documents: [summary()] };
			if (cmd === 'get_import_capabilities') return capabilities;
			if (cmd === 'get_import_failures') return failures;
		});

		const data = await loadPage(undefined, depends);

		expect(depends).toHaveBeenCalledWith(dataKeys.collection('col1'));
		expect(depends).toHaveBeenCalledWith(dataKeys.listing('col1'));
		expect(invoked.find((call) => call.cmd === 'get_documents')?.args).toEqual({
			collectionId: 'col1',
			query: '',
			includeTrashed: false,
			offset: 0,
			limit: 25,
		});
		expect(data).toEqual({
			view: 'active',
			query: '',
			page: 1,
			pageSize: 25,
			total: 1,
			documents: [summary()],
			capabilities,
			failures,
		});
	});

	it('reads a later page of all-documents filename matches with a bounded offset', async () => {
		const invoked: Array<{ cmd: string; args: Record<string, unknown> }> = [];
		mockIPC((cmd, args) => {
			invoked.push({ cmd, args: (args ?? {}) as Record<string, unknown> });
			if (cmd === 'get_documents') return { total: 60, documents: [trashed] };
			if (cmd === 'get_import_capabilities') return capabilities;
			if (cmd === 'get_import_failures') return [];
		});

		const data = await loadPage(
			'http://localhost/collections/col1/documents?view=all&page=3&q=archived+%26+signed',
		);

		expect(invoked.find((call) => call.cmd === 'get_documents')?.args).toEqual({
			collectionId: 'col1',
			query: 'archived & signed',
			includeTrashed: true,
			offset: 50,
			limit: 25,
		});
		expect(data).toMatchObject({
			view: 'all',
			query: 'archived & signed',
			page: 3,
			pageSize: 25,
			total: 60,
		});
	});

	it('treats a whitespace-only filename query as browsing', async () => {
		const ipc = vi.fn((cmd) => {
			if (cmd === 'get_documents') return { total: 1, documents: [summary()] };
			if (cmd === 'get_import_capabilities') return capabilities;
			if (cmd === 'get_import_failures') return [];
		});
		mockIPC(ipc);

		const data = await loadPage('/collections/col1/documents?q=++');

		expect(ipc).toHaveBeenCalledWith('get_documents', {
			collectionId: 'col1',
			query: '',
			includeTrashed: false,
			offset: 0,
			limit: 25,
		});
		expect(data.documents).toEqual([summary()]);
	});

	it('falls back to the first page when a page would overflow its offset', async () => {
		const invoked: Array<{ cmd: string; args: Record<string, unknown> }> = [];
		mockIPC((cmd, args) => {
			invoked.push({ cmd, args: (args ?? {}) as Record<string, unknown> });
			if (cmd === 'get_documents') return { total: 0, documents: [] };
			if (cmd === 'get_import_capabilities') return capabilities;
			if (cmd === 'get_import_failures') return [];
		});

		// The page number is a safe integer, but the byte offset it maps to is not.
		const data = await loadPage(
			'http://localhost/collections/col1/documents?page=360287970189700',
		);

		expect(invoked.find((call) => call.cmd === 'get_documents')?.args).toEqual({
			collectionId: 'col1',
			query: '',
			includeTrashed: false,
			offset: 0,
			limit: 25,
		});
		expect(data.page).toBe(1);
	});

	it('falls back to the first page for absent or invalid page input', async () => {
		mockIPC((cmd) => {
			if (cmd === 'get_documents') return { total: 0, documents: [] };
			if (cmd === 'get_import_capabilities') return capabilities;
			if (cmd === 'get_import_failures') return [];
		});

		const negative = await loadPage('/collections/col1/documents?page=-4');
		const nonsense = await loadPage('/collections/col1/documents?page=abc');

		expect(negative.page).toBe(1);
		expect(nonsense.page).toBe(1);
	});
});

describe('Collection documents page', () => {
	it('shows import failure details without interaction', () => {
		renderPage({ failures });

		const list = screen.getByRole('list', { name: 'Import failures' });
		expect(within(list).getByText('/tmp/bad.pdf: invalid PDF')).toBeVisible();
	});

	it('explains the empty collection and offers importing documents', () => {
		renderPage({
			documents: [],
			total: 0,
			collection: { ...collection, document_count: 0 },
		});

		expect(screen.getByText('No documents yet')).toBeInTheDocument();
		expect(
			screen.queryByRole('list', { name: 'Import failures' }),
		).not.toBeInTheDocument();
		expect(
			screen.getByText(
				'Documents you import or that arrive from colleagues syncing this collection will appear here as they become available.',
			),
		).toBeInTheDocument();
		expect(
			screen.getByRole('button', { name: 'Add files' }),
		).toBeInTheDocument();
	});

	it('shows no filename matches instead of an empty collection', () => {
		renderPage({ query: 'missing.pdf', documents: [], total: 0 });

		expect(screen.getByText('No matching documents')).toBeVisible();
		expect(screen.queryByText('No documents yet')).not.toBeInTheDocument();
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
			'/collections/col1/documents?view=all&page=1&q=',
			undefined,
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
			'/collections/col1/documents?view=all&page=1&q=',
			undefined,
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
			'/collections/col1/documents?view=all&page=1&q=',
			undefined,
		);
	});

	it('resets to the first page without dropping the query when the membership filter changes', async () => {
		renderPage({ query: 'report', total: 60, page: 3 });

		await fireEvent.click(screen.getByRole('button', { name: 'All' }));
		expect(goto).toHaveBeenCalledWith(
			'/collections/col1/documents?view=all&page=1&q=report',
			undefined,
		);

		await fireEvent.click(screen.getByRole('button', { name: 'Active' }));
		expect(goto).toHaveBeenCalledWith(
			'/collections/col1/documents?view=active&page=1&q=report',
			undefined,
		);
	});

	it('keeps the typed filename when switching views before the search returns', async () => {
		renderPage({ query: 'report' });
		await fireEvent.input(screen.getByRole('searchbox'), {
			target: { value: 'invoices' },
		});
		await fireEvent.click(screen.getByRole('button', { name: 'All' }));
		expect(goto).toHaveBeenLastCalledWith(
			'/collections/col1/documents?view=all&page=1&q=invoices',
			undefined,
		);
	});

	it('keeps the filename query when paging through matches', async () => {
		renderPage({ query: 'report', total: 60, page: 2 });

		expect(
			screen.getByRole('searchbox', { name: 'Search by filename' }),
		).toHaveValue('report');
		expect(screen.getByRole('status')).toHaveTextContent(
			'60 matching documents',
		);
		expect(screen.getByText('Page 2 of 3')).toBeInTheDocument();

		await fireEvent.click(screen.getByRole('button', { name: 'Next' }));
		expect(goto).toHaveBeenCalledWith(
			'/collections/col1/documents?view=active&page=3&q=report',
			undefined,
		);

		await fireEvent.click(screen.getByRole('button', { name: 'Previous' }));
		expect(goto).toHaveBeenCalledWith(
			'/collections/col1/documents?view=active&page=1&q=report',
			undefined,
		);
	});

	it('searches beyond the rendered page as the query changes and browses when it is cleared', async () => {
		const matchName = 'Budget & notes.pdf';
		const match = summary({ id: 'outside-page', name: matchName });
		const ipc = vi.fn((cmd: string, args?: unknown) => {
			if (cmd === 'get_documents') {
				return (args as { query: string }).query === 'Budget & notes'
					? { documents: [match], total: 1 }
					: { documents: [summary()], total: 60 };
			}
			if (cmd === 'get_import_capabilities') return capabilities;
			if (cmd === 'get_import_failures') return [];
		});
		mockIPC(ipc);

		const listHref = '/collections/col1/documents';
		const params = { collectionId: 'col1' };
		const rendered = render(Page, {
			props: {
				params,
				data: pageData(await loadPage(`${listHref}?view=all&page=3`)),
			},
		});
		const input = screen.getByRole('searchbox', { name: 'Search by filename' });
		expect(screen.queryByText(matchName)).not.toBeInTheDocument();
		const searchOptions = { replace: true, reset: false };

		ipc.mockClear();
		await fireEvent.input(input, { target: { value: 'Budget & notes' } });
		const [searchedHref] = vi.mocked(goto).mock.lastCall!;
		expect(goto).toHaveBeenLastCalledWith(
			`${listHref}?view=all&page=1&q=Budget+%26+notes`,
			searchOptions,
		);
		await rendered.rerender({
			params,
			data: pageData(await loadPage(searchedHref)),
		});
		expect(ipc).toHaveBeenCalledWith('get_documents', {
			collectionId: 'col1',
			query: 'Budget & notes',
			includeTrashed: true,
			offset: 0,
			limit: 25,
		});
		expect(screen.getByText(matchName)).toBeVisible();
		expect(screen.queryByText('report.pdf')).not.toBeInTheDocument();

		ipc.mockClear();
		await fireEvent.input(input, { target: { value: '' } });
		const [browseHref] = vi.mocked(goto).mock.lastCall!;
		expect(goto).toHaveBeenLastCalledWith(
			`${listHref}?view=all&page=1&q=`,
			searchOptions,
		);
		await rendered.rerender({
			params,
			data: pageData(await loadPage(browseHref)),
		});
		expect(ipc).toHaveBeenCalledWith('get_documents', {
			collectionId: 'col1',
			query: '',
			includeTrashed: true,
			offset: 0,
			limit: 25,
		});
		expect(screen.getByText('report.pdf')).toBeVisible();
		expect(screen.queryByText(matchName)).not.toBeInTheDocument();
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

describe('Bulk document actions', () => {
	const secondPageDocument = summary({ id: 'doc26', name: 'notes.pdf' });

	function checkbox(name: string) {
		return screen.getByRole('checkbox', { name: `Select ${name}` });
	}

	it('keeps ID selection through pagination and refreshed rows', async () => {
		const ipc = vi.fn((cmd) => {
			if (cmd === 'preview_document_batch') return { selected: 2, eligible: 2 };
		});
		mockIPC(ipc);
		const rendered = renderPage({ total: 26 });
		await fireEvent.click(checkbox('report.pdf'));
		await fireEvent.click(screen.getByRole('button', { name: 'Next' }));
		expect(goto).toHaveBeenLastCalledWith(
			'/collections/col1/documents?view=active&page=2&q=',
			undefined,
		);

		const params = { collectionId: 'col1' };
		await rendered.rerender({
			params,
			data: pageData({ page: 2, total: 26, documents: [secondPageDocument] }),
		});
		expect(screen.getByText('1 selected')).toBeVisible();
		await fireEvent.click(checkbox('notes.pdf'));
		await rendered.rerender({
			params,
			data: pageData({
				total: 26,
				documents: [summary({ name: 'renamed.pdf' })],
			}),
		});
		expect(checkbox('renamed.pdf')).toBeChecked();
		expect(screen.getByText('2 selected')).toBeVisible();

		await fireEvent.click(
			screen.getByRole('button', { name: 'Trash selected…' }),
		);
		expect(await screen.findByRole('dialog')).toHaveTextContent(
			'2 selected, 2 eligible',
		);
		expect(ipc).toHaveBeenCalledWith('preview_document_batch', {
			collectionId: 'col1',
			documentIds: ['doc1', 'doc26'],
			action: 'trash',
		});
	});

	it('clears selection on query and view changes without applying a stale Select all response', async () => {
		const matches = Promise.withResolvers<string[]>();
		const ipc = vi.fn((cmd) => {
			if (cmd === 'get_matching_document_ids') return matches.promise;
		});
		mockIPC(ipc);
		const rendered = renderPage({ query: ' re ' });
		await fireEvent.click(checkbox('report.pdf'));
		await fireEvent.click(
			screen.getByRole('button', { name: 'Select all matching documents' }),
		);
		expect(ipc).toHaveBeenCalledWith('get_matching_document_ids', {
			collectionId: 'col1',
			query: 're',
			includeTrashed: false,
		});
		await fireEvent.input(screen.getByRole('searchbox'), {
			target: { value: 'report' },
		});
		expect(checkbox('report.pdf')).not.toBeChecked();

		const params = { collectionId: 'col1' };
		await rendered.rerender({ params, data: pageData({ query: 'report' }) });
		await act(() => matches.resolve(['doc1', 'doc26']));
		expect(screen.getByText('0 selected')).toBeVisible();
		expect(checkbox('report.pdf')).not.toBeChecked();
		expect(
			screen.getByRole('button', { name: 'Trash selected…' }),
		).toBeDisabled();

		await fireEvent.click(checkbox('report.pdf'));
		await fireEvent.click(screen.getByRole('button', { name: 'All' }));
		await rendered.rerender({
			params,
			data: pageData({ query: 'report', view: 'all' }),
		});
		expect(checkbox('report.pdf')).not.toBeChecked();
	});

	it('previews all matches, then trashes the frozen IDs in the original collection despite changed eligibility', async () => {
		const unnamed = summary({ id: 'unnamed', name: null, membership: null });
		const ids = ['doc1', 'doc26', 'unnamed'];
		const eligible = new Set(['doc1', 'doc26']);
		const preview = Promise.withResolvers<{
			selected: number;
			eligible: number;
		}>();
		const ipc = vi.fn((cmd, args) => {
			if (cmd === 'get_matching_document_ids') return ids;
			if (cmd === 'preview_document_batch') return preview.promise;
			if (cmd === 'trash_documents') {
				const documentIds = (args as { documentIds: string[] }).documentIds;
				const completed = documentIds.filter((id) => eligible.has(id)).length;
				return {
					completed,
					skipped: documentIds.length - completed,
					failed: 0,
				};
			}
		});
		mockIPC(ipc);
		const rendered = renderPage({
			view: 'all',
			documents: [summary(), unnamed],
			total: ids.length,
		});
		expect(checkbox('Document unnamed')).toBeDisabled();
		await fireEvent.click(
			screen.getByRole('button', { name: 'Select all matching documents' }),
		);
		expect(await screen.findByText('3 selected')).toBeVisible();
		expect(ipc).toHaveBeenCalledWith('get_matching_document_ids', {
			collectionId: 'col1',
			query: '',
			includeTrashed: true,
		});

		await fireEvent.click(
			screen.getByRole('button', { name: 'Trash selected…' }),
		);
		expect(ipc).toHaveBeenCalledWith('preview_document_batch', {
			collectionId: 'col1',
			documentIds: ids,
			action: 'trash',
		});
		await fireEvent.click(
			screen.getByRole('button', { name: 'Clear selection' }),
		);
		await fireEvent.click(checkbox('report.pdf'));
		preview.resolve({ selected: ids.length, eligible: eligible.size });
		const dialog = await screen.findByRole('dialog', {
			name: 'Trash selected documents',
		});
		expect(dialog).toHaveTextContent('3 selected, 2 eligible');

		eligible.delete('doc26');
		await rendered.rerender({
			params: { collectionId: 'col2' },
			data: pageData({
				view: 'all',
				collection: { ...collection, id: 'col2', name: 'Invoices' },
			}),
		});
		expect(checkbox('report.pdf')).not.toBeChecked();
		expect(dialog).toHaveTextContent('Climate Research');
		await fireEvent.click(
			within(dialog).getByRole('button', { name: 'Trash documents' }),
		);
		expect(
			await screen.findByText(/1 completed, 2 skipped, 0 failed/),
		).toBeVisible();
		expect(ipc).toHaveBeenCalledWith('trash_documents', {
			collectionId: 'col1',
			documentIds: ids,
		});
		expect(invalidate).toHaveBeenCalledWith(dataKeys.collection('col1'));
		expect(invalidate).not.toHaveBeenCalledWith(dataKeys.collection('col2'));
	});

	it('shows zero eligibility without offering to run re-extraction', async () => {
		const ipc = vi.fn((cmd) => {
			if (cmd === 'preview_document_batch') return { selected: 1, eligible: 0 };
		});
		mockIPC(ipc);
		renderPage({ view: 'all', documents: [trashed] });
		await fireEvent.click(checkbox('archived.pdf'));
		await fireEvent.click(
			screen.getByRole('button', { name: 'Re-extract selected…' }),
		);
		const dialog = await screen.findByRole('dialog', {
			name: 'Re-extract selected documents',
		});
		expect(dialog).toHaveTextContent('1 selected, 0 eligible');
		expect(
			within(dialog).getByRole('button', { name: 'Re-extract' }),
		).toBeDisabled();
		expect(ipc.mock.calls.map(([command]) => command)).toEqual([
			'preview_document_batch',
		]);
	});

	it('uses one edited OCR snapshot for the entire batch without saving defaults', async () => {
		const settings: OcrSettings = {
			preferences: {
				engine: 'automatic',
				languages: ['eng'],
				tessdata: 'fast',
				paddle_model: null,
			},
			tesseract_languages: ['eng', 'deu'],
			paddle_languages: ['eng'],
		};
		const report = Promise.withResolvers<{
			completed: number;
			skipped: number;
			failed: number;
		}>();
		const ipc = vi.fn((cmd) => {
			if (cmd === 'preview_document_batch') return { selected: 2, eligible: 2 };
			if (cmd === 'get_ocr_settings') return settings;
			if (cmd === 'reextract_documents') return report.promise;
		});
		mockIPC(ipc);
		renderPage({ documents: [summary(), secondPageDocument] });
		await fireEvent.click(checkbox('report.pdf'));
		await fireEvent.click(checkbox('notes.pdf'));
		await fireEvent.click(
			screen.getByRole('button', { name: 'Re-extract selected…' }),
		);
		const dialog = within(
			await screen.findByRole('dialog', {
				name: 'Re-extract selected documents',
			}),
		);
		expect(dialog.getByText(/2 selected, 2 eligible/)).toBeVisible();
		const engine = dialog.getByLabelText('OCR engine');
		expect(engine).toHaveDisplayValue('Automatic');
		await userEvent.selectOptions(engine, 'Tesseract only');
		await userEvent.selectOptions(
			dialog.getByLabelText('Add an OCR language'),
			'German',
		);
		await fireEvent.click(dialog.getByRole('button', { name: 'Re-extract' }));

		expect(ipc.mock.calls.map(([command]) => command)).toEqual([
			'preview_document_batch',
			'get_ocr_settings',
			'reextract_documents',
		]);
		expect(ipc).toHaveBeenCalledWith('reextract_documents', {
			collectionId: 'col1',
			documentIds: ['doc1', 'doc26'],
			preferences: {
				engine: 'tesseract',
				languages: ['eng', 'deu'],
				tessdata: 'fast',
				paddle_model: null,
			},
		});
		expect(engine).toBeDisabled();
		await fireEvent.click(dialog.getByRole('button', { name: 'Close' }));
		expect(invalidate).not.toHaveBeenCalled();
		report.resolve({ completed: 1, skipped: 0, failed: 1 });
		expect(
			await screen.findByText(/1 completed, 0 skipped, 1 failed/),
		).toBeVisible();
		expect(invalidate).toHaveBeenCalledWith(dataKeys.collection('col1'));
	});
});
