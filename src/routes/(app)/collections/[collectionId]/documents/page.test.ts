import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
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
import { emit } from '@tauri-apps/api/event';
import { open } from '@tauri-apps/plugin-dialog';
import { goto, invalidate, snapshot } from '$app/navigation';
import { page } from '$app/state';
import { dataKeys, startInvalidationListeners } from '#lib/invalidation.js';
import {
	pipelineProgress,
	searchCoverage,
} from '../../../../../tests/fixtures/pipeline';
import Page from './+page.svelte';
import DetailPage from './[documentId]/+page@[collectionId].svelte';
import { load as loadLayout } from './+layout';
import { load } from './+page';
import type { OcrSettings } from '#lib/types/ocr.js';
import type { PageProps } from './$types';
import type {
	Collection,
	DocumentSummary,
	DocumentWindow,
	ImportCapabilities,
	ImportFailure,
	SearchCoverage,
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

let notifyResize: () => void;

beforeEach(() => {
	vi.mocked(open).mockReset();
	// jsdom does not lay out or resize the scroll region.
	vi.spyOn(HTMLElement.prototype, 'clientHeight', 'get').mockReturnValue(576);
	vi.stubGlobal(
		'ResizeObserver',
		class {
			constructor(callback: () => void) {
				notifyResize = callback;
			}
			observe() {}
			disconnect() {}
		},
	);
});

afterEach(() => {
	vi.restoreAllMocks();
	vi.unstubAllGlobals();
});

function documentWindow(
	documents = [summary()],
	total = documents.length,
	offset = 0,
	version = 'v1',
): DocumentWindow {
	return { documents, offset, total, version };
}

type PageOverrides = Partial<PageProps['data']> & {
	documents?: DocumentSummary[];
	total?: number;
};

function pageData({
	documents,
	total,
	...overrides
}: PageOverrides = {}): PageProps['data'] {
	return {
		collections: [collection],
		collection,
		provider: { current: null, status: providerStatus },
		providerError: null,
		progress: undefined,
		view: 'active',
		query: '',
		listing: documentWindow(documents, total),
		failures: [],
		...overrides,
	};
}

const params = { collectionId: 'col1' };

function renderPage(overrides?: PageOverrides) {
	const data = pageData(overrides);
	return render(Page, {
		props: { params: { collectionId: data.collection.id }, data },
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

it('opens a document with the searched view as the return destination', async () => {
	const listUrl = '/collections/col1/documents?view=all&q=report';
	page.url = new URL(listUrl, 'http://localhost');
	renderPage({ view: 'all', query: 'report' });
	await fireEvent.click(screen.getByRole('link', { name: /report.pdf/ }));
	expect(goto).toHaveBeenCalledWith('/collections/col1/documents/doc1', {
		state: { documentListHref: listUrl },
	});
});

describe('Collection documents load', () => {
	it('registers both dependencies and reads only one bounded active window', async () => {
		const depends = vi.fn();
		const ipc = vi.fn((cmd) => {
			if (cmd === 'get_documents') return documentWindow();
		});
		mockIPC(ipc);

		const data = await loadPage(undefined, depends);

		expect(depends).toHaveBeenCalledWith(dataKeys.collection('col1'));
		expect(depends).toHaveBeenCalledWith(dataKeys.listing('col1'));
		expect(ipc).toHaveBeenCalledExactlyOnceWith('get_documents', {
			collectionId: 'col1',
			query: '',
			includeTrashed: false,
			offset: 0,
			limit: 80,
		});
		expect(data).toEqual({
			view: 'active',
			query: '',
			listing: documentWindow(),
		});
	});

	it('reads all-documents filename matches from the start without using a page parameter', async () => {
		const ipc = vi.fn((cmd) => {
			if (cmd === 'get_documents') return documentWindow([trashed], 60);
		});
		mockIPC(ipc);

		const data = await loadPage(
			'http://localhost/collections/col1/documents?view=all&page=3&q=archived+%26+signed',
		);

		expect(ipc).toHaveBeenCalledExactlyOnceWith('get_documents', {
			collectionId: 'col1',
			query: 'archived & signed',
			includeTrashed: true,
			offset: 0,
			limit: 80,
		});
		expect(data).toMatchObject({
			view: 'all',
			query: 'archived & signed',
			listing: documentWindow([trashed], 60),
		});
	});

	it('treats a whitespace-only filename query as browsing', async () => {
		const ipc = vi.fn((cmd) => {
			if (cmd === 'get_documents') return documentWindow();
		});
		mockIPC(ipc);

		const data = await loadPage('/collections/col1/documents?q=++');

		expect(ipc).toHaveBeenCalledWith('get_documents', {
			collectionId: 'col1',
			query: '',
			includeTrashed: false,
			offset: 0,
			limit: 80,
		});
		expect(data.listing.documents).toEqual([summary()]);
	});
});

describe('Filename search coverage', () => {
	it('keeps verified rows usable during lag, but does not claim incomplete results are exhaustive', async () => {
		const target = { ...collection, id: 'coverage' };
		const params = { collectionId: target.id };
		const matches = Promise.withResolvers<string[]>();
		const ipc = vi.fn((cmd) => {
			if (cmd === 'get_matching_document_ids') return matches.promise;
		});
		mockIPC(ipc, { shouldMockEvents: true });
		await startInvalidationListeners();

		let revision = 0;
		const publish = (search: Partial<SearchCoverage>) =>
			act(() =>
				emit(
					'pipeline-progress',
					pipelineProgress(target.id, {
						revision: ++revision,
						search: searchCoverage(search),
					}),
				),
			);
		const initial = pageData({ collection: target, query: 'report' });
		await publish({ catalog: 'checking' });
		const rendered = render(Page, { props: { data: initial, params } });
		expect(screen.getByText('Checking the document list…')).toBeVisible();
		expect(screen.queryByText('report.pdf')).not.toBeInTheDocument();
		expect(screen.queryByText('1 matching document')).not.toBeInTheDocument();
		expect(screen.queryByText('No matching documents')).not.toBeInTheDocument();

		await publish({ catalog: 'updating' });
		const selectAll = () =>
			screen.getByRole('button', { name: 'Select all matching documents' });
		expect(screen.getByText(/Updating the document list/)).toBeVisible();
		expect(screen.getByRole('link', { name: /report.pdf/ })).toBeVisible();
		expect(screen.queryByText('1 matching document')).not.toBeInTheDocument();
		expect(screen.getByRole('listitem')).toHaveAttribute('aria-setsize', '-1');
		expect(selectAll()).toBeDisabled();
		expect(
			screen.getByRole('checkbox', { name: 'Select report.pdf' }),
		).toBeEnabled();
		await userEvent.setup().click(selectAll());
		expect(ipc).not.toHaveBeenCalled();

		await publish({ evidence: 'incomplete', waiting: 1 });
		expect(
			screen.queryByText(/Updating the document list/),
		).not.toBeInTheDocument();
		expect(screen.getByText('1 matching document')).toBeVisible();
		expect(selectAll()).toBeEnabled();
		await fireEvent.click(selectAll());
		expect(
			screen.getByRole('button', { name: 'Selecting matches…' }),
		).toBeDisabled();
		await publish({ catalog: 'incomplete' });
		await act(() => matches.resolve(['doc1']));
		expect(screen.getByText(/The document list is incomplete/)).toBeVisible();
		expect(selectAll()).toBeDisabled();
		expect(
			screen.getByRole('checkbox', { name: 'Select report.pdf' }),
		).not.toBeChecked();

		await publish({ catalog: 'unavailable' });
		expect(screen.getByText(/filename search are unavailable/)).toBeVisible();
		expect(screen.getByRole('searchbox')).toBeDisabled();
		expect(screen.queryByText('report.pdf')).not.toBeInTheDocument();

		await rendered.rerender({
			data: pageData({ collection: target, query: 'other', documents: [] }),
			params,
		});
		await publish({ unnamed: 1 });
		expect(
			screen.getByText('Waiting for filenames to sync for 1 document.'),
		).toBeVisible();
		expect(screen.queryByText('No matching documents')).not.toBeInTheDocument();
		expect(screen.queryByText('0 matching documents')).not.toBeInTheDocument();

		await publish({});
		expect(screen.queryByText(/Waiting for filenames/)).not.toBeInTheDocument();
		expect(screen.getByText('No matching documents')).toBeVisible();
	});
});

describe('Collection documents page', () => {
	it('shows the collection’s retained failures without interaction', async () => {
		mockIPC((cmd) => {
			if (cmd === 'get_import_failures') return failures;
		});
		const data = await loadLayout({
			params,
			depends: vi.fn(),
		} as unknown as Parameters<typeof loadLayout>[0]);
		renderPage(data);

		const list = screen.getByRole('list', { name: 'Import failures' });
		expect(within(list).getByText('/tmp/bad.pdf: invalid PDF')).toBeVisible();
	});

	it('keeps large import reports bounded and lets the reader reach every failure', async () => {
		const report = Array.from({ length: 11 }, (_, i) => ({
			path: `scan-${i}.pdf`,
			message: 'invalid PDF',
		}));
		renderPage({ failures: report });
		const list = within(screen.getByRole('list', { name: 'Import failures' }));
		const next = screen.getByRole('button', { name: 'Next failures' });
		const previous = screen.getByRole('button', { name: 'Previous failures' });
		expect(previous).toBeDisabled();
		expect(list.getAllByRole('listitem')).toHaveLength(5);
		expect(list.getByText('scan-0.pdf: invalid PDF')).toBeVisible();
		await fireEvent.click(next);
		expect(list.getByText('scan-5.pdf: invalid PDF')).toBeVisible();
		await fireEvent.click(next);
		expect(list.getAllByRole('listitem')).toHaveLength(1);
		expect(list.getByText('scan-10.pdf: invalid PDF')).toBeVisible();
		expect(next).toBeDisabled();
		await fireEvent.click(previous);
		expect(list.getByText('scan-5.pdf: invalid PDF')).toBeVisible();
	});

	it('explains an empty All view and offers importing documents', () => {
		renderPage({
			view: 'all',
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
		expect(screen.queryByText('No active documents')).not.toBeInTheDocument();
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
				'If the first sync fails, join again with the same invitation while you’re both online.',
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
			expect(invalidate).toHaveBeenCalledWith('app:collection:col1', true),
		);
		expect(invalidate).toHaveBeenCalledWith('app:collections', true);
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
		expect(screen.getByText(/Trashed by a1b2c3d4…/)).toHaveTextContent(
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
			expect(invalidate).toHaveBeenCalledWith('app:collection:col1', true),
		);
		expect(invoked).toEqual([{ collectionId: 'col1', documentId: 'doc2' }]);
	});

	it('keeps each row action disabled until its own request finishes', async () => {
		const trash = Promise.withResolvers<null>();
		const restore = Promise.withResolvers<null>();
		mockIPC((cmd) => {
			if (cmd === 'trash_document') return trash.promise;
			if (cmd === 'restore_document') return restore.promise;
		});

		renderPage({ view: 'all', documents: [summary(), trashed] });
		const trashButton = screen.getByRole('button', { name: 'Trash document' });
		const restoreButton = screen.getByRole('button', { name: 'Restore' });
		await fireEvent.click(trashButton);
		await fireEvent.click(
			within(screen.getByRole('dialog')).getByRole('button', {
				name: 'Trash document',
			}),
		);
		expect(trashButton).toBeDisabled();
		expect(restoreButton).toBeEnabled();

		await fireEvent.click(restoreButton);
		expect(trashButton).toBeDisabled();
		expect(restoreButton).toBeDisabled();

		await act(() => restore.resolve(null));
		await waitFor(() => expect(restoreButton).toBeEnabled());
		expect(trashButton).toBeDisabled();

		await act(() => trash.resolve(null));
		await waitFor(() => expect(trashButton).toBeEnabled());
	});

	it('offers import and All when the collection has no active documents', async () => {
		renderPage({
			documents: [],
			// The collection count excludes Trash.
			collection: { ...collection, document_count: 0 },
		});

		expect(screen.getByText('No active documents')).toBeVisible();
		expect(screen.getByText(/documents are in Trash/)).toBeVisible();
		expect(screen.getByRole('button', { name: 'Add files' })).toBeEnabled();
		await fireEvent.click(
			screen.getByRole('button', { name: 'View all documents' }),
		);
		expect(goto).toHaveBeenCalledWith(
			'/collections/col1/documents?view=all&q=',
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
			'/collections/col1/documents?view=all&q=',
			undefined,
		);
	});

	it('keeps the query when the membership filter changes', async () => {
		renderPage({ query: 'report' });

		await fireEvent.click(screen.getByRole('button', { name: 'All' }));
		expect(goto).toHaveBeenCalledWith(
			'/collections/col1/documents?view=all&q=report',
			undefined,
		);

		await fireEvent.click(screen.getByRole('button', { name: 'Active' }));
		expect(goto).toHaveBeenCalledWith(
			'/collections/col1/documents?view=active&q=report',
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
			'/collections/col1/documents?view=all&q=invoices',
			undefined,
		);
	});

	it('searches beyond the rendered window as the query changes and browses when it is cleared', async () => {
		const matchName = 'Budget & notes.pdf';
		const match = summary({ id: 'outside-window', name: matchName });
		const ipc = vi.fn((cmd: string, args?: unknown) => {
			if (cmd === 'get_documents') {
				return (args as { query: string }).query === 'Budget & notes'
					? documentWindow([match])
					: documentWindow();
			}
		});
		mockIPC(ipc);

		const listHref = '/collections/col1/documents';
		const params = { collectionId: 'col1' };
		const rendered = render(Page, {
			props: {
				params,
				data: pageData(await loadPage(`${listHref}?view=all`)),
			},
		});
		const input = screen.getByRole('searchbox', { name: 'Search by filename' });
		expect(screen.queryByText(matchName)).not.toBeInTheDocument();
		const searchOptions = { replace: true, reset: false };

		ipc.mockClear();
		await fireEvent.input(input, { target: { value: 'Budget & notes' } });
		const [searchedHref] = vi.mocked(goto).mock.lastCall!;
		expect(goto).toHaveBeenLastCalledWith(
			`${listHref}?view=all&q=Budget+%26+notes`,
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
			limit: 80,
		});
		expect(screen.getByText(matchName)).toBeVisible();
		expect(screen.queryByText('report.pdf')).not.toBeInTheDocument();

		ipc.mockClear();
		await fireEvent.input(input, { target: { value: '' } });
		const [browseHref] = vi.mocked(goto).mock.lastCall!;
		expect(goto).toHaveBeenLastCalledWith(
			`${listHref}?view=all&q=`,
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
			limit: 80,
		});
		expect(screen.getByText('report.pdf')).toBeVisible();
		expect(screen.queryByText(matchName)).not.toBeInTheDocument();
	});

	it('uses the extractor’s supported extensions in the file picker', async () => {
		vi.mocked(open).mockResolvedValue(null);
		mockIPC((cmd) => {
			if (cmd === 'get_import_capabilities') return capabilities;
		});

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
			if (cmd === 'get_import_capabilities') return capabilities;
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
			expect(invalidate).toHaveBeenCalledWith('app:collection:col1', true),
		);
		expect(addFiles).toBeEnabled();
		expect(screen.queryByText('new.pdf')).not.toBeInTheDocument();
		requests[0].finish();
		await waitFor(() => expect(invalidate).toHaveBeenCalledTimes(4));
	});

	it('shows why an import could not be started', async () => {
		vi.mocked(open).mockResolvedValue(['/tmp/report.pdf']);
		mockIPC((cmd) => {
			if (cmd === 'get_import_capabilities') return capabilities;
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

const catalogTotal = 30_000;

interface CatalogRead {
	query: string;
	offset: number;
	limit: number;
	anchorDocumentId?: string | null;
}

function catalogWindow(
	{ offset, limit, anchorDocumentId }: CatalogRead,
	{
		shift = 0,
		version = 'v1',
		missingAnchor = false,
		total = catalogTotal,
	} = {},
) {
	const rank =
		anchorDocumentId && !missingAnchor
			? Number(anchorDocumentId.replace('catalog-', '')) + shift
			: Math.min(offset, total - 1);
	const documents = Array.from(
		{ length: Math.min(limit, total - rank) },
		(_, index) => {
			const original = rank + index - shift;
			return summary({
				id: `catalog-${original}`,
				name: `${version}-${original}.pdf`,
			});
		},
	);
	return documentWindow(documents, total, rank, version);
}

function serveCatalog(read: (args: CatalogRead) => unknown) {
	const ipc = vi.fn((command, args) => {
		if (command === 'get_documents') return read(args as CatalogRead);
		if (command === 'trash_documents')
			return { completed: 2, skipped: 0, failed: 0 };
	});
	mockIPC(ipc);
	return ipc;
}

/** Model the nested scroll container and the space the controls take above the list. */
function layout() {
	const region = screen.getByRole('region', { name: 'Document results' });
	const list = screen.getByRole('list', { name: 'Documents' });
	const scroll = region.closest<HTMLElement>('.overflow-y-auto')!;
	const height = () => Number.parseFloat(list.style.height);
	const pitch = height() / catalogTotal;
	const listTop = () =>
		screen.queryByRole('list', { name: 'Import failures' }) ? 486 : 310;
	let top = scroll.scrollTop;
	Object.defineProperties(scroll, {
		scrollHeight: {
			get: () => Math.max(scroll.clientHeight, listTop() + height() + 24),
		},
		scrollTop: {
			get: () =>
				(top = Math.min(top, scroll.scrollHeight - scroll.clientHeight)),
			set: (value: number) => {
				top = Math.max(
					0,
					Math.min(value, scroll.scrollHeight - scroll.clientHeight),
				);
			},
		},
	});
	vi.spyOn(scroll, 'getBoundingClientRect').mockImplementation(
		() => new DOMRect(10, 78, 960, 576),
	);
	vi.spyOn(region, 'getBoundingClientRect').mockImplementation(
		() => new DOMRect(34, 78 + listTop() - scroll.scrollTop, 912, height()),
	);
	const position = (rank: number, within = 0) =>
		listTop() + rank * pitch + within;
	return {
		entry: screen.getByRole('group', { name: 'Scroll document results' }),
		list,
		scroll,
		position,
		async jump(rank: number, within = 0) {
			scroll.scrollTop = position(rank, within);
			await fireEvent.scroll(scroll);
		},
	};
}

const catalogLink = (version: string, rank: number) => ({
	name: new RegExp(`${version}-${rank}\\.pdf`),
});

describe('Virtual document results', () => {
	it('jumps to a bounded deep window, retaining offscreen IDs in bulk selection', async () => {
		const ipc = serveCatalog(catalogWindow);
		renderPage(await loadPage());
		const viewport = layout();
		const first = screen.getByRole('checkbox', { name: 'Select v1-0.pdf' });
		first.focus();
		await fireEvent.click(first);
		await viewport.jump(12_345, 17);
		const deepLink = await screen.findByRole('link', catalogLink('v1', 12_345));

		expect(viewport.entry).toHaveFocus();
		expect(first).not.toBeInTheDocument();
		expect(deepLink.closest('li')).toHaveAttribute('aria-posinset', '12346');
		expect(deepLink.closest('li')).toHaveAttribute('aria-setsize', '30000');
		expect(within(viewport.list).getAllByRole('listitem').length).toBeLessThan(
			30,
		);
		expect(
			screen.queryByRole('navigation', { name: 'Document pages' }),
		).not.toBeInTheDocument();
		const reads = ipc.mock.calls.filter(([cmd]) => cmd === 'get_documents');
		expect(reads).toHaveLength(2);
		const { offset, limit } = reads[1][1] as CatalogRead;
		expect(offset).toBeGreaterThan(12_200);
		expect(offset + limit).toBeGreaterThan(12_345);
		expect(limit).toBeLessThanOrEqual(200);

		await fireEvent.click(
			screen.getByRole('checkbox', { name: 'Select v1-12345.pdf' }),
		);
		expect(screen.getByText('2 selected')).toBeVisible();
		await fireEvent.click(
			screen.getByRole('button', { name: 'Trash selected…' }),
		);
		const dialog = screen.getByRole('dialog', {
			name: 'Trash selected documents',
		});
		expect(dialog).toHaveTextContent(
			'Trash 2 selected documents in “Climate Research”?',
		);
		await fireEvent.click(
			within(dialog).getByRole('button', { name: 'Trash documents' }),
		);
		expect(ipc).toHaveBeenCalledWith('trash_documents', {
			collectionId: 'col1',
			documentIds: ['catalog-0', 'catalog-12345'],
		});
		expect(
			await screen.findByText(/Trash in “Climate Research”: 2 completed/),
		).toBeVisible();
	});

	it('keeps native Tab and row actions while the list entry and rows can scroll by keyboard', async () => {
		serveCatalog(catalogWindow);
		renderPage(await loadPage());
		const viewport = layout();
		await viewport.jump(0);
		viewport.entry.focus();
		await userEvent.tab();
		const checkbox = screen.getByRole('checkbox', { name: 'Select v1-0.pdf' });
		expect(checkbox).toHaveFocus();
		await userEvent.keyboard(' ');
		expect(checkbox).toBeChecked();
		await userEvent.tab();
		const link = screen.getByRole('link', catalogLink('v1', 0));
		expect(link).toHaveFocus();
		await userEvent.keyboard('{PageDown}');
		expect(viewport.scroll.scrollTop).toBeGreaterThan(viewport.position(0));
		expect(viewport.entry).toHaveFocus();
		expect(link).not.toBeInTheDocument();
	});

	it('ignores a late scroll window after a newer offset wins and after the query changes', async () => {
		const pending: {
			args: CatalogRead;
			resolve: (window: DocumentWindow) => void;
		}[] = [];
		serveCatalog((args) => {
			if (args.query)
				return documentWindow(
					[summary({ id: 'notes', name: 'notes.pdf' })],
					1,
					0,
					'searched',
				);
			if (args.offset === 0) return catalogWindow(args);
			return new Promise<DocumentWindow>((resolve) =>
				pending.push({ args, resolve }),
			);
		});
		const rendered = renderPage(await loadPage());
		const viewport = layout();
		await viewport.jump(5000);
		await viewport.jump(10_000, 65);
		const indicator = screen.getByText('Loading documents…');
		expect(indicator).toBeVisible();
		// The loading notice starts at the scrollport, not above it at the row boundary.
		expect(indicator.parentElement).toHaveStyle({
			top: `${viewport.position(10_000, 65) - viewport.position(0)}px`,
		});
		const [older, newer] = pending;
		await act(() =>
			newer.resolve(catalogWindow(newer.args, { version: 'v2' })),
		);
		expect(
			await screen.findByRole('link', catalogLink('v2', 10_000)),
		).toBeVisible();
		await act(async () => {
			older.resolve(catalogWindow(older.args));
			await new Promise((resolve) => setTimeout(resolve, 0));
		});
		expect(screen.getByRole('link', catalogLink('v2', 10_000))).toBeVisible();
		expect(indicator).not.toBeInTheDocument();
		expect(viewport.scroll.scrollTop).toBe(viewport.position(10_000, 65));
		expect(pending).toHaveLength(2);

		await viewport.jump(18_000);
		const oldQuery = pending[2];
		await fireEvent.input(screen.getByRole('searchbox'), {
			target: { value: 'notes' },
		});
		// The previous query cannot publish even during the pending route navigation.
		await act(async () => {
			oldQuery.resolve(catalogWindow(oldQuery.args));
			await new Promise((resolve) => setTimeout(resolve, 0));
		});
		expect(
			screen.queryByRole('link', catalogLink('v1', 18_000)),
		).not.toBeInTheDocument();
		const [href] = vi.mocked(goto).mock.lastCall!;
		await rendered.rerender({ params, data: pageData(await loadPage(href)) });
		expect(
			await screen.findByRole('link', { name: /notes.pdf/ }),
		).toBeVisible();
		expect(viewport.scroll.scrollTop).toBe(0);
	});

	it.each([false, true])(
		'restores a deep anchor after invalidation (missing: %s)',
		async (missingAnchor) => {
			let version = 'v1';
			const anchor = Promise.withResolvers<void>();
			const ipc = serveCatalog(async (args) => {
				if (args.anchorDocumentId) await anchor.promise;
				return catalogWindow(args, {
					version,
					shift: version === 'v1' ? 0 : 13,
					missingAnchor,
				});
			});
			const rendered = renderPage(await loadPage());
			const viewport = layout();
			await viewport.jump(8200, 24);
			await screen.findByRole('link', catalogLink('v1', 8200));

			version = 'v2';
			ipc.mockClear();
			await rendered.rerender({
				params,
				data: pageData({ ...(await loadPage()), failures }),
			});
			await act(notifyResize);
			await fireEvent.scroll(viewport.scroll); // A notice without movement doesn't overtake the anchor.
			expect(screen.getByRole('link', catalogLink('v1', 8200))).toBeVisible();
			expect(viewport.list).toHaveAttribute('aria-busy', 'true');
			await act(() => anchor.resolve());
			const restoredRank = missingAnchor ? 8200 : 8213;
			const link = await screen.findByRole(
				'link',
				catalogLink('v2', restoredRank - 13),
			);
			expect(ipc).toHaveBeenCalledWith(
				'get_documents',
				expect.objectContaining({ offset: 0 }),
			);
			expect(ipc).toHaveBeenCalledWith(
				'get_documents',
				expect.objectContaining({
					offset: 8200,
					anchorDocumentId: 'catalog-8200',
				}),
			);
			expect(viewport.scroll.scrollTop).toBe(
				viewport.position(restoredRank, 24),
			);
			expect(link.closest('li')).toHaveAttribute(
				'aria-posinset',
				String(restoredRank + 1),
			);
			expect(
				within(viewport.list).queryByRole('link', { name: /^v1-/ }),
			).not.toBeInTheDocument();
			await act(notifyResize);
			await fireEvent.scroll(viewport.scroll);
			expect(
				ipc.mock.calls.filter(([cmd]) => cmd === 'get_documents'),
			).toHaveLength(2);
		},
	);

	it.each(['keyboard', 'thumb'])(
		'lets newer %s scrolling overtake an anchored refresh',
		async (method) => {
			let version = 'v1';
			const anchor = Promise.withResolvers<void>();
			const ipc = serveCatalog(async (args) => {
				if (args.anchorDocumentId === 'catalog-8200') await anchor.promise;
				return catalogWindow(args, {
					version,
					shift: version === 'v1' ? 0 : 13,
				});
			});
			const rendered = renderPage(await loadPage());
			const viewport = layout();
			await viewport.jump(8200, 24);
			await screen.findByRole('link', catalogLink('v1', 8200));

			version = 'v2';
			await rendered.rerender({ params, data: pageData(await loadPage()) });
			expect(ipc).toHaveBeenCalledWith(
				'get_documents',
				expect.objectContaining({ anchorDocumentId: 'catalog-8200' }),
			);
			let expectedTop: number;
			let expectedLink: ReturnType<typeof catalogLink>;
			if (method === 'keyboard') {
				// This scroll stayed in the old window: keep the new top ID, not its old rank.
				viewport.entry.focus();
				await userEvent.keyboard('{ArrowDown}');
				expectedTop = viewport.position(8214, 24);
				expectedLink = catalogLink('v2', 8201);
			} else {
				expectedTop = viewport.position(12_000, 65);
				expectedLink = catalogLink('v2', 11_987);
				// Simulate the read completing before the thumb movement's scroll event.
				viewport.scroll.scrollTop = expectedTop;
				anchor.resolve();
			}
			await screen.findByRole('link', expectedLink);
			if (method === 'keyboard') {
				await act(async () => {
					anchor.resolve();
					await new Promise((resolve) => setTimeout(resolve, 0));
				});
			}
			expect(viewport.scroll.scrollTop).toBe(expectedTop);
			expect(screen.getByRole('link', expectedLink)).toBeVisible();
		},
	);

	it.each([13, 100])(
		'preserves the latest loaded top row across a numeric version change (shift: %s)',
		async (shift) => {
			const numeric = Promise.withResolvers<void>();
			const anchor = Promise.withResolvers<void>();
			const ipc = serveCatalog(async (args) => {
				if (args.offset === 0) return catalogWindow(args);
				await (args.anchorDocumentId ? anchor.promise : numeric.promise);
				return catalogWindow(args, { version: 'v2', shift });
			});
			renderPage(await loadPage());
			const viewport = layout();
			await viewport.jump(70, 21);
			await viewport.jump(73, 35); // Still inside the old window and sharing the numeric read.
			await act(() => numeric.resolve());
			if (shift === 100) {
				await waitFor(() =>
					expect(ipc).toHaveBeenCalledWith(
						'get_documents',
						expect.objectContaining({
							anchorDocumentId: 'catalog-73',
							offset: 73,
						}),
					),
				);
				expect(screen.getByRole('link', catalogLink('v1', 73))).toBeVisible();
				await act(() => anchor.resolve());
			}
			const link = await screen.findByRole('link', catalogLink('v2', 73));
			expect(link.closest('li')).toHaveAttribute(
				'aria-posinset',
				String(74 + shift),
			);
			expect(viewport.scroll.scrollTop).toBe(viewport.position(73 + shift, 35));
			expect(
				ipc.mock.calls.filter(([cmd]) => cmd === 'get_documents'),
			).toHaveLength(shift === 100 ? 3 : 2);
		},
	);

	it('fills the incomplete tail exposed when a deep numeric read shrinks the list', async () => {
		const deep = Promise.withResolvers<void>();
		const tail = Promise.withResolvers<void>();
		const ipc = serveCatalog(async (args) => {
			if (args.offset === 0) return catalogWindow(args);
			await (args.offset > 100 ? deep.promise : tail.promise);
			return catalogWindow(args, { version: 'v2', total: 100 });
		});
		renderPage(await loadPage());
		const viewport = layout();
		await viewport.jump(10_000, 65);
		await act(() => deep.resolve());
		await waitFor(() =>
			expect(ipc).toHaveBeenCalledWith(
				'get_documents',
				expect.objectContaining({ offset: 20 }),
			),
		);
		expect(viewport.scroll.scrollTop).toBe(viewport.position(92, 24));
		expect(viewport.list).toHaveAttribute('aria-busy', 'true');
		await act(notifyResize);
		await fireEvent.scroll(viewport.scroll);
		await act(() => tail.resolve());
		const first = await screen.findByRole('link', catalogLink('v2', 92));
		expect(first.closest('li')).toHaveAttribute('aria-setsize', '100');
		expect(screen.getByRole('link', catalogLink('v2', 99))).toBeVisible();
		expect(viewport.list).toHaveAttribute('aria-busy', 'false');
		await act(notifyResize);
		expect(
			ipc.mock.calls.filter(([cmd]) => cmd === 'get_documents'),
		).toHaveLength(3);
	});

	it.each(['history', 'detail back'])(
		'restores the document and intra-row position on %s',
		async (path) => {
			const listHref = '/collections/col1/documents?view=all&q=pdf';
			page.url = new URL(listHref, 'http://localhost');
			let shift = 0;
			const ipc = serveCatalog((args) =>
				catalogWindow(args, { shift, version: shift ? 'v2' : 'v1' }),
			);
			const original = renderPage(await loadPage(listHref));
			const viewport = layout();
			await viewport.jump(5300, 29);
			const link = await screen.findByRole('link', catalogLink('v1', 5301));
			await fireEvent.click(link);
			// With the router mocked, simulate its snapshot boundary around navigation.
			const previous = vi.mocked(snapshot).mock.lastCall![0].capture();
			const [, options] = vi.mocked(goto).mock.lastCall!;
			original.unmount();
			if (path === 'detail back') {
				page.state = options!.state!;
				const detail = render(DetailPage, {
					props: {
						params: { ...params, documentId: 'catalog-5301' },
						data: {
							...pageData(),
							summary: null,
							view: {
								kind: 'problem',
								revision: null,
								problem: {
									title: 'No extraction',
									message: 'Waiting for content',
								},
							},
						},
					},
				});
				const backLink = screen.getByRole('link', {
					name: 'Back to documents',
				});
				expect(backLink).toHaveAttribute('href', listHref);
				const back = vi.spyOn(history, 'back').mockImplementation(() => {});
				await fireEvent.click(backLink);
				expect(back).toHaveBeenCalledOnce();
				detail.unmount();
				page.state = {};
			}

			shift = 22;
			renderPage(await loadPage(listHref));
			const returned = layout();
			await act(() => vi.mocked(snapshot).mock.lastCall![0].restore(previous));
			expect(
				await screen.findByRole('link', catalogLink('v2', 5300)),
			).toBeVisible();
			expect(ipc).toHaveBeenCalledWith(
				'get_documents',
				expect.objectContaining({
					query: 'pdf',
					includeTrashed: true,
					offset: 5300,
					anchorDocumentId: 'catalog-5300',
				}),
			);
			expect(returned.scroll.scrollTop).toBe(returned.position(5322, 29));
			expect(screen.getByRole('searchbox')).toHaveValue('pdf');
		},
	);
});

describe('Bulk document actions', () => {
	const secondPageDocument = summary({ id: 'doc26', name: 'notes.pdf' });

	function checkbox(name: string) {
		return screen.getByRole('checkbox', { name: `Select ${name}` });
	}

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

	it('trashes all selected matches in the original collection and reports skipped documents', async () => {
		const unnamed = summary({ id: 'unnamed', name: null, membership: null });
		const ids = ['doc1', 'doc26', 'unnamed'];
		const ipc = vi.fn((cmd) => {
			if (cmd === 'get_matching_document_ids') return ids;
			if (cmd === 'trash_documents')
				return { completed: 1, skipped: 2, failed: 0 };
		});
		mockIPC(ipc);
		const rendered = renderPage({
			view: 'all',
			documents: [summary(), secondPageDocument, unnamed],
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
		ipc.mockClear();

		await fireEvent.click(
			screen.getByRole('button', { name: 'Trash selected…' }),
		);
		const dialog = screen.getByRole('dialog', {
			name: 'Trash selected documents',
		});
		expect(ipc).not.toHaveBeenCalled();

		await rendered.rerender({
			params: { collectionId: 'col2' },
			data: pageData({
				view: 'active',
				collection: { ...collection, id: 'col2', name: 'Invoices' },
			}),
		});
		expect(checkbox('report.pdf')).not.toBeChecked();
		expect(dialog).toHaveTextContent(
			'Trash 3 selected documents in “Climate Research”?',
		);
		expect(dialog).toHaveTextContent('View: All.');
		await fireEvent.click(
			within(dialog).getByRole('button', { name: 'Trash documents' }),
		);
		expect(
			await screen.findByText(
				/Trash in “Climate Research”: 1 completed, 2 skipped, 0 failed/,
			),
		).toBeVisible();
		expect(ipc).toHaveBeenCalledExactlyOnceWith('trash_documents', {
			collectionId: 'col1',
			documentIds: ids,
		});
		expect(invalidate).toHaveBeenCalledWith(dataKeys.collection('col1'), true);
		expect(invalidate).not.toHaveBeenCalledWith(
			dataKeys.collection('col2'),
			true,
		);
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
			if (cmd === 'get_ocr_settings') return settings;
			if (cmd === 'reextract_documents') return report.promise;
		});
		mockIPC(ipc);
		renderPage({ view: 'all', documents: [summary(), trashed] });
		await fireEvent.click(checkbox('report.pdf'));
		await fireEvent.click(checkbox('archived.pdf'));
		await fireEvent.click(
			screen.getByRole('button', { name: 'Re-extract selected…' }),
		);
		const dialog = within(
			await screen.findByRole('dialog', {
				name: 'Re-extract selected documents',
			}),
		);
		expect(
			dialog.getByText(/Re-extract 2 selected documents in “Climate Research”/),
		).toBeVisible();
		const engine = dialog.getByLabelText('OCR engine');
		expect(engine).toHaveDisplayValue('Automatic');
		await userEvent.selectOptions(engine, 'Tesseract only');
		await userEvent.selectOptions(
			dialog.getByLabelText('Add an OCR language'),
			'German',
		);
		await fireEvent.click(dialog.getByRole('button', { name: 'Re-extract' }));

		expect(ipc).toHaveBeenCalledTimes(2);
		expect(ipc).toHaveBeenCalledWith('reextract_documents', {
			collectionId: 'col1',
			documentIds: ['doc1', 'doc2'],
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
		report.resolve({ completed: 1, skipped: 1, failed: 0 });
		expect(
			await screen.findByText(/1 completed, 1 skipped, 0 failed/),
		).toBeVisible();
		expect(invalidate).toHaveBeenCalledWith(dataKeys.collection('col1'), true);
	});
});
