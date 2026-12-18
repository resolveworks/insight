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
import { formatTimestamp } from '#lib/format.js';
import { dataKeys, registerListeners } from '#lib/invalidation.js';
import {
	importing,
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
			status: 'selected',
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
		view: 'documents',
		trashOnly: false,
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
	const listUrl = '/collections/col1/documents?q=report';
	page.url = new URL(listUrl, 'http://localhost');
	renderPage({ query: 'report' });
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
			trashed: false,
			offset: 0,
			limit: 80,
		});
		expect(data).toEqual({
			view: 'documents',
			trashOnly: false,
			query: '',
			listing: documentWindow(),
		});
	});

	it('reads Trash filename matches from the start without using a page parameter', async () => {
		const ipc = vi.fn((cmd) => {
			if (cmd === 'get_documents') return documentWindow([trashed], 60);
		});
		mockIPC(ipc);

		const data = await loadPage(
			'http://localhost/collections/col1/documents?view=trash&page=3&q=archived+%26+signed',
		);

		expect(ipc).toHaveBeenCalledExactlyOnceWith('get_documents', {
			collectionId: 'col1',
			query: 'archived & signed',
			trashed: true,
			offset: 0,
			limit: 80,
		});
		expect(data).toMatchObject({
			view: 'trash',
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
			trashed: false,
			offset: 0,
			limit: 80,
		});
		expect(data.listing.documents).toEqual([summary()]);
	});
});

describe('Filename search coverage', () => {
	it('keeps the same listing summary as each file is indexed during import', async () => {
		const target = { ...collection, id: 'importing' };
		mockIPC(() => null, { shouldMockEvents: true });
		await registerListeners();
		renderPage({ collection: target });
		const updates = ['updating', 'ready', 'updating'] as const;
		for (const [index, catalog] of updates.entries()) {
			await act(() =>
				emit('pipeline-progress', {
					...importing(target.id),
					revision: index + 1,
					search: searchCoverage({ catalog }),
				}),
			);
			expect(screen.getByText('1 shown')).toBeVisible();
			expect(
				screen.queryByText(/Updating the document list/),
			).not.toBeInTheDocument();
			expect(
				screen.getByRole('checkbox', { name: 'Select all documents' }),
			).toBeDisabled();
			expect(
				screen.getByRole('checkbox', { name: 'Select report.pdf' }),
			).toBeEnabled();
		}
		await act(() =>
			emit('pipeline-progress', pipelineProgress(target.id, { revision: 4 })),
		);
		expect(screen.getByText('1 document')).toBeVisible();
		expect(
			screen.getByRole('checkbox', { name: 'Select all documents' }),
		).toBeEnabled();
	});

	it('keeps verified rows usable during lag, but does not claim incomplete results are exhaustive', async () => {
		const target = { ...collection, id: 'coverage' };
		const params = { collectionId: target.id };
		const matches = Promise.withResolvers<string[]>();
		const ipc = vi.fn((cmd) => {
			if (cmd === 'get_matching_document_ids') return matches.promise;
		});
		mockIPC(ipc, { shouldMockEvents: true });
		await registerListeners();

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
		expect(screen.getByRole('searchbox')).toBeDisabled();
		expect(screen.queryByText('report.pdf')).not.toBeInTheDocument();
		expect(screen.queryByText('1 matching document')).not.toBeInTheDocument();
		expect(screen.queryByText('No matching documents')).not.toBeInTheDocument();

		await publish({ catalog: 'updating' });
		const selectAll = () =>
			screen.getByRole('checkbox', { name: 'Select all matching documents' });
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
			screen.getByRole('checkbox', { name: 'Select all matching documents' }),
		).toBeDisabled();
		await publish({ catalog: 'incomplete' });
		await act(() => matches.resolve(['doc1']));
		expect(
			screen.getByText('The document list may be incomplete or out of date.'),
		).toBeVisible();
		expect(selectAll()).toBeDisabled();
		expect(
			screen.getByRole('checkbox', { name: 'Select report.pdf' }),
		).not.toBeChecked();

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
	it('loads and shows retained failures separately from the collection and filename listing', async () => {
		mockIPC(
			(cmd) => {
				if (cmd === 'get_import_failures') return failures;
			},
			{ shouldMockEvents: true },
		);
		const depends = vi.fn();
		const data = await loadLayout({
			params,
			depends,
		} as unknown as Parameters<typeof loadLayout>[0]);
		renderPage(data);

		expect(depends).toHaveBeenCalledExactlyOnceWith('app:import-failures:col1');
		const list = screen.getByRole('list', { name: 'Import failures' });
		expect(within(list).getByText('/tmp/bad.pdf: invalid PDF')).toBeVisible();
	});

	it('paginates retained failures and lets the reader reach every failure', async () => {
		renderPage({
			failures: Array.from({ length: 11 }, (_, i) => ({
				path: `scan-${i}.pdf`,
				message: 'invalid PDF',
			})),
		});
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

	it('offers one way to add files and a route to Trash in an empty collection', async () => {
		mockIPC(() => documentWindow([]));
		renderPage({
			...(await loadPage()),
			collection: { ...collection, document_count: 0 },
		});
		expect(screen.getByText('No documents yet')).toBeVisible();
		expect(screen.getByRole('button', { name: 'Add files' })).toBeEnabled();
		expect(screen.queryByRole('checkbox')).not.toBeInTheDocument();
		expect(screen.getByRole('link', { name: 'Trash' })).toHaveAttribute(
			'href',
			'/collections/col1/documents?view=trash',
		);
		expect(
			screen.queryByRole('region', { name: 'Document selection' }),
		).not.toBeInTheDocument();
	});

	it('keeps empty Trash separate from a new collection', () => {
		renderPage({ view: 'trash', documents: [] });
		expect(screen.getByText('Trash is empty')).toBeVisible();
		expect(
			screen.queryByRole('button', { name: 'Add files' }),
		).not.toBeInTheDocument();
		expect(screen.getByRole('link', { name: 'Documents' })).toHaveAttribute(
			'href',
			'/collections/col1/documents',
		);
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
		expect(screen.queryByText('Extracted')).not.toBeInTheDocument();
		expect(
			screen.getByRole('button', { name: 'Move report.pdf to Trash' }),
		).toBeInTheDocument();
		expect(
			screen.queryByText('Partial search coverage'),
		).not.toBeInTheDocument();
	});

	it('distinguishes unindexed text from a missing record', () => {
		renderPage({ documents: [summary({ partially_indexed: null })], total: 1 });
		expect(screen.getByText('Text not indexed')).toBeVisible();
		expect(screen.queryByText('Waiting for content')).not.toBeInTheDocument();
		expect(screen.getByRole('link', { name: /report\.pdf/ })).toHaveAttribute(
			'href',
			'/collections/col1/documents/doc1',
		);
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
		expect(
			screen.queryByRole('link', { name: /Document doc9/ }),
		).not.toBeInTheDocument();
		expect(
			screen.queryByRole('button', { name: 'Move report.pdf to Trash' }),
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

	it('trashes a document through the command and then re-reads the collection', async () => {
		const invoked: unknown[] = [];
		mockIPC((cmd, args) => {
			if (cmd === 'trash_document') {
				invoked.push(args);
				return null;
			}
		});

		renderPage();
		const checkbox = screen.getByRole('checkbox', {
			name: 'Select report.pdf',
		});
		await fireEvent.click(checkbox);
		await fireEvent.click(
			screen.getByRole('button', { name: 'Move report.pdf to Trash' }),
		);
		expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
		expect(await screen.findByText(/1 document moved to Trash/)).toBeVisible();
		expect(screen.getByRole('link', { name: 'View Trash' })).toHaveAttribute(
			'href',
			'/collections/col1/documents?view=trash',
		);
		await waitFor(() =>
			expect(invalidate).toHaveBeenCalledWith('app:collection:col1', true),
		);
		expect(invalidate).toHaveBeenCalledWith('app:collections', true);
		await waitFor(() => expect(checkbox).not.toBeChecked());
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

		renderPage({ view: 'trash', documents: [trashed], total: 1 });

		expect(screen.getByText('archived.pdf')).toBeInTheDocument();
		expect(
			screen.getByText(`Trashed ${formatTimestamp('2024-02-20T14:45:00Z')}`),
		).toBeVisible();
		expect(
			screen.queryByRole('link', { name: /archived\.pdf/ }),
		).not.toBeInTheDocument();

		await fireEvent.click(
			screen.getByRole('button', { name: 'Restore archived.pdf' }),
		);
		expect(await screen.findByText('1 document restored.')).toBeVisible();
		await waitFor(() =>
			expect(invalidate).toHaveBeenCalledWith('app:collection:col1', true),
		);
		expect(invoked).toEqual([{ collectionId: 'col1', documentId: 'doc2' }]);
	});

	it('keeps each row action disabled until its own request finishes', async () => {
		const first = Promise.withResolvers<null>();
		const second = Promise.withResolvers<null>();
		mockIPC((cmd, args) => {
			if (cmd === 'trash_document')
				return (args as { documentId: string }).documentId === 'doc1'
					? first.promise
					: second.promise;
		});
		renderPage({
			documents: [summary(), summary({ id: 'doc2', name: 'other.pdf' })],
		});
		const one = screen.getByRole('button', {
			name: 'Move report.pdf to Trash',
		});
		const two = screen.getByRole('button', { name: 'Move other.pdf to Trash' });
		await fireEvent.click(one);
		expect(one).toBeDisabled();
		expect(two).toBeEnabled();
		await fireEvent.click(two);
		expect(two).toBeDisabled();
		await act(() => second.resolve(null));
		await waitFor(() => expect(two).toBeEnabled());
		expect(one).toBeDisabled();
		await act(() => first.resolve(null));
		await waitFor(() => expect(one).toBeEnabled());
	});

	it('explains how to restore files when every document is in Trash', async () => {
		mockIPC((cmd, args) => {
			if (cmd === 'get_documents')
				return documentWindow(
					(args as { trashed: boolean }).trashed ? [trashed] : [],
				);
		});
		renderPage({
			...(await loadPage()),
			collection: { ...collection, document_count: 0 },
		});

		expect(screen.getByText('All documents are in Trash')).toBeVisible();
		expect(screen.getByRole('button', { name: 'Add files' })).toBeEnabled();
		expect(screen.getByRole('link', { name: 'Trash' })).toHaveAttribute(
			'href',
			'/collections/col1/documents?view=trash',
		);
	});

	it('keeps Trash reachable without collection metadata', () => {
		renderPage({
			documents: [],
			collection: { ...collection, name: null, document_count: 0 },
		});
		expect(screen.getByRole('link', { name: 'Trash' })).toHaveAttribute(
			'href',
			'/collections/col1/documents?view=trash',
		);
	});

	it('preserves the current search in view links, including while typing', async () => {
		const rendered = renderPage({ query: 'report' });
		const documents = screen.getByRole('link', { name: 'Documents' });
		const trash = screen.getByRole('link', { name: 'Trash' });
		expect(documents).toHaveAttribute('aria-current', 'page');
		expect(trash).toHaveAttribute(
			'href',
			'/collections/col1/documents?view=trash&q=report',
		);
		await fireEvent.input(screen.getByRole('searchbox'), {
			target: { value: 'notes & invoices' },
		});
		expect(trash).toHaveAttribute(
			'href',
			'/collections/col1/documents?view=trash&q=notes+%26+invoices',
		);
		await rendered.rerender({
			params,
			data: pageData({
				query: 'notes & invoices',
				view: 'trash',
				documents: [],
			}),
		});
		expect(trash).toHaveAttribute('aria-current', 'page');
		expect(documents).toHaveAttribute(
			'href',
			'/collections/col1/documents?q=notes+%26+invoices',
		);
		expect(
			screen.queryByRole('button', { name: 'Add files' }),
		).not.toBeInTheDocument();
	});

	it('searches beyond the rendered window as the query changes and browses when it is cleared', async () => {
		const matchName = 'Budget & notes.pdf';
		const match = { ...trashed, id: 'outside-window', name: matchName };
		const ipc = vi.fn((cmd: string, args?: unknown) => {
			if (cmd === 'get_documents') {
				return (args as { query: string }).query === 'Budget & notes'
					? documentWindow([match])
					: documentWindow([trashed]);
			}
		});
		mockIPC(ipc);

		const listHref = '/collections/col1/documents';
		const params = { collectionId: 'col1' };
		const rendered = render(Page, {
			props: {
				params,
				data: pageData(await loadPage(`${listHref}?view=trash`)),
			},
		});
		const input = screen.getByRole('searchbox', { name: 'Search Trash' });
		expect(screen.queryByText(matchName)).not.toBeInTheDocument();
		const searchOptions = { replace: true, reset: false };

		ipc.mockClear();
		await fireEvent.input(input, { target: { value: 'Budget & notes' } });
		const [searchedHref] = vi.mocked(goto).mock.lastCall!;
		expect(goto).toHaveBeenLastCalledWith(
			`${listHref}?view=trash&q=Budget+%26+notes`,
			searchOptions,
		);
		await rendered.rerender({
			params,
			data: pageData(await loadPage(searchedHref)),
		});
		expect(ipc).toHaveBeenCalledWith('get_documents', {
			collectionId: 'col1',
			query: 'Budget & notes',
			trashed: true,
			offset: 0,
			limit: 80,
		});
		expect(screen.getByText(matchName)).toBeVisible();
		expect(screen.queryByText('archived.pdf')).not.toBeInTheDocument();

		ipc.mockClear();
		await fireEvent.input(input, { target: { value: '' } });
		const [browseHref] = vi.mocked(goto).mock.lastCall!;
		expect(goto).toHaveBeenLastCalledWith(
			`${listHref}?view=trash`,
			searchOptions,
		);
		await rendered.rerender({
			params,
			data: pageData(await loadPage(browseHref)),
		});
		expect(ipc).toHaveBeenCalledWith('get_documents', {
			collectionId: 'col1',
			query: '',
			trashed: true,
			offset: 0,
			limit: 80,
		});
		expect(screen.getByText('archived.pdf')).toBeVisible();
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

	it('opens only one picker on double-click and re-enables Add files on cancel', async () => {
		const picker = Promise.withResolvers<null>();
		vi.mocked(open).mockReturnValue(picker.promise);
		mockIPC((cmd) => {
			if (cmd === 'get_import_capabilities') return capabilities;
		});
		renderPage();
		const addFiles = screen.getByRole('button', { name: 'Add files' });

		await userEvent.setup().dblClick(addFiles);
		expect(open).toHaveBeenCalledTimes(1);
		expect(addFiles).toBeDisabled();

		await act(() => picker.resolve(null));
		expect(addFiles).toBeEnabled();
	});

	it('can add more files while the first import command is pending', async () => {
		const requests: Array<{ args: unknown; finish: () => void }> = [];
		vi.mocked(open)
			.mockResolvedValueOnce(['/tmp/report.pdf'])
			.mockResolvedValueOnce(['/tmp/new.pdf']);
		mockIPC((cmd, args) => {
			if (cmd === 'get_import_capabilities') return capabilities;
			if (cmd === 'start_import') {
				return new Promise<void>((finish) => requests.push({ args, finish }));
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

		expect(await screen.findByRole('alert')).toHaveTextContent('disk full');
		expect(invalidate).not.toHaveBeenCalled();
	});

	it('shows why a document action failed', async () => {
		mockIPC((cmd) => {
			if (cmd === 'trash_document') throw new Error('not writable');
		});

		renderPage();

		await fireEvent.click(
			screen.getByRole('button', { name: 'Move report.pdf to Trash' }),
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
			screen.getByRole('button', { name: 'Move to Trash' }),
		);
		expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
		expect(ipc).toHaveBeenCalledWith('trash_documents', {
			collectionId: 'col1',
			documentIds: ['catalog-0', 'catalog-12345'],
		});
		expect(await screen.findByText(/2 documents moved to Trash/)).toBeVisible();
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
		await viewport.jump(10_000, 49);
		const indicator = screen.getByText('Loading documents…');
		expect(indicator).toBeVisible();
		// The loading notice starts at the scrollport, not above it at the row boundary.
		expect(indicator.parentElement).toHaveStyle({
			top: `${viewport.position(10_000, 49) - viewport.position(0)}px`,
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
		expect(viewport.scroll.scrollTop).toBe(viewport.position(10_000, 49));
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
				expectedTop = viewport.position(12_000, 49);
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
		await viewport.jump(10_000, 49);
		await act(() => deep.resolve());
		await waitFor(() =>
			expect(ipc).toHaveBeenCalledWith(
				'get_documents',
				expect.objectContaining({ offset: 20 }),
			),
		);
		expect(viewport.scroll.scrollTop).toBe(
			viewport.position(100) + 24 - viewport.scroll.clientHeight,
		);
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
			const listHref = '/collections/col1/documents?q=pdf';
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
							history: null,
							view: {
								kind: 'problem',
								document: null,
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
					trashed: false,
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

	it('shows batch actions only while documents are selected', async () => {
		renderPage({ query: '  ' });
		const bar = within(
			screen.getByRole('region', { name: 'Document selection' }),
		);
		function expectBrowsing() {
			expect(bar.getByText('1 document')).toBeVisible();
			expect(
				bar.getByRole('checkbox', { name: 'Select all documents' }),
			).toBeEnabled();
			expect(bar.queryByText('0 selected')).not.toBeInTheDocument();
			expect(
				bar.queryByRole('button', { name: /Trash|Re-extract|Clear/ }),
			).not.toBeInTheDocument();
		}
		expectBrowsing();
		await fireEvent.click(checkbox('report.pdf'));
		expect(bar.getByText('1 selected')).toBeVisible();
		expect(bar.getByRole('button', { name: 'Move to Trash' })).toBeEnabled();
		expect(bar.getByRole('button', { name: 'Re-extract…' })).toBeEnabled();
		await fireEvent.click(bar.getByRole('button', { name: 'Clear selection' }));
		expectBrowsing();
		expect(checkbox('report.pdf')).not.toBeChecked();
	});

	it('clears selection on query and view changes without applying a stale Select all response', async () => {
		const matches = Promise.withResolvers<string[]>();
		const ipc = vi.fn((cmd) => {
			if (cmd === 'get_matching_document_ids') return matches.promise;
		});
		mockIPC(ipc);
		const rendered = renderPage({
			query: ' re ',
			documents: [summary(), secondPageDocument],
		});
		await fireEvent.click(checkbox('report.pdf'));
		await fireEvent.click(
			screen.getByRole('checkbox', { name: 'Select all matching documents' }),
		);
		expect(ipc).toHaveBeenCalledWith('get_matching_document_ids', {
			collectionId: 'col1',
			query: 're',
			trashed: false,
		});
		await fireEvent.input(screen.getByRole('searchbox'), {
			target: { value: 'report' },
		});
		expect(checkbox('report.pdf')).not.toBeChecked();

		const params = { collectionId: 'col1' };
		await rendered.rerender({ params, data: pageData({ query: 'report' }) });
		await act(() => matches.resolve(['doc1', 'doc26']));
		expect(screen.queryByText('0 selected')).not.toBeInTheDocument();
		expect(checkbox('report.pdf')).not.toBeChecked();
		expect(
			screen.queryByRole('button', { name: 'Move to Trash' }),
		).not.toBeInTheDocument();

		await fireEvent.click(checkbox('report.pdf'));
		await rendered.rerender({
			params,
			data: pageData({ query: 'report', view: 'trash' }),
		});
		expect(checkbox('report.pdf')).not.toBeChecked();
	});

	it('drops trashed documents from selection without clearing a later selection', async () => {
		const report = Promise.withResolvers<{
			completed: number;
			skipped: number;
			failed: number;
		}>();
		mockIPC((cmd) => {
			if (cmd === 'trash_documents') return report.promise;
		});
		renderPage({
			documents: [summary(), summary({ id: 'later', name: 'later.pdf' })],
		});
		await fireEvent.click(checkbox('report.pdf'));
		await fireEvent.click(
			screen.getByRole('button', { name: 'Move to Trash' }),
		);
		await fireEvent.click(checkbox('later.pdf'));
		await act(() => report.resolve({ completed: 1, skipped: 0, failed: 0 }));
		expect(await screen.findByText(/1 document moved to Trash/)).toBeVisible();
		expect(checkbox('report.pdf')).not.toBeChecked();
		expect(checkbox('later.pdf')).toBeChecked();
		expect(screen.getByText('1 selected')).toBeVisible();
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
		renderPage({ documents: [summary(), secondPageDocument, unnamed] });
		expect(checkbox('Document unnamed')).toBeDisabled();
		await fireEvent.click(
			screen.getByRole('checkbox', { name: 'Select all documents' }),
		);
		expect(await screen.findByText('3 selected')).toBeVisible();
		expect(ipc).toHaveBeenCalledWith('get_matching_document_ids', {
			collectionId: 'col1',
			query: '',
			trashed: false,
		});
		ipc.mockClear();

		await fireEvent.click(
			screen.getByRole('button', { name: 'Move to Trash' }),
		);
		expect(
			await screen.findByText(/1 document moved to Trash. 2 skipped/),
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

	it('selects all matching IDs in Trash, including offscreen matches, and restores them immediately', async () => {
		const ids = Array.from({ length: 300 }, (_, i) => `doc${i}`);
		const ipc = vi.fn((cmd) => {
			if (cmd === 'get_matching_document_ids') return ids;
			if (cmd === 'restore_documents')
				return { completed: 298, skipped: 1, failed: 1 };
		});
		mockIPC(ipc);
		const documents = ids
			.slice(0, 80)
			.map((id) => ({ ...trashed, id, name: `archived-${id}.pdf` }));
		renderPage({
			view: 'trash',
			query: 'archived',
			documents,
			total: ids.length,
		});
		const master = checkbox('all matching documents');
		expect(master).not.toBeChecked();
		await fireEvent.click(checkbox('archived-doc0.pdf'));
		expect(master).toBePartiallyChecked();
		await fireEvent.click(master);
		expect(await screen.findByText('300 selected')).toBeVisible();
		expect(master).toBeChecked();
		expect(ipc).toHaveBeenCalledWith('get_matching_document_ids', {
			collectionId: 'col1',
			query: 'archived',
			trashed: true,
		});
		expect(
			screen.queryByRole('button', {
				name: /Re-extract|Move to Trash|Add files/,
			}),
		).not.toBeInTheDocument();
		await fireEvent.click(screen.getByRole('button', { name: 'Restore' }));
		expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
		expect(ipc).toHaveBeenCalledWith('restore_documents', {
			collectionId: 'col1',
			documentIds: ids,
		});
		expect(
			await screen.findByText(/298 documents restored. 1 skipped. 1 failed/),
		).toBeVisible();
		expect(invalidate).toHaveBeenCalledWith(dataKeys.collection('col1'), true);
		expect(master).not.toBeChecked();
		expect(checkbox('archived-doc0.pdf')).not.toBeChecked();
	});

	it('clears with a checked master checkbox or Escape, except in a search field', async () => {
		renderPage();
		const row = checkbox('report.pdf');
		const master = checkbox('all documents');
		await fireEvent.click(row);
		expect(master).toBeChecked();
		await fireEvent.click(master);
		expect(row).not.toBeChecked();
		await fireEvent.click(row);
		await fireEvent.keyDown(screen.getByRole('searchbox'), { key: 'Escape' });
		expect(row).toBeChecked();
		await fireEvent.keyDown(row, { key: 'Escape' });
		expect(row).not.toBeChecked();
		expect(master).not.toBeChecked();
	});

	it('keeps focus in the toolbar when an action removes its own button', async () => {
		mockIPC((cmd) => {
			if (cmd === 'trash_documents')
				return { completed: 1, skipped: 0, failed: 0 };
		});
		renderPage({ documents: [summary(), secondPageDocument] });
		const user = userEvent.setup();
		await user.click(checkbox('report.pdf'));
		await user.click(screen.getByRole('button', { name: 'Clear selection' }));
		expect(checkbox('all documents')).toHaveFocus();
		await user.click(checkbox('report.pdf'));
		await user.click(screen.getByRole('button', { name: 'Move to Trash' }));
		expect(await screen.findByText(/1 document moved to Trash/)).toBeVisible();
		expect(checkbox('all documents')).toHaveFocus();
	});

	it('does not claim a peer’s replacement document is selected just because the count is unchanged', async () => {
		const listing = documentWindow([secondPageDocument], 1, 0, 'v2');
		mockIPC((cmd) => {
			if (cmd === 'get_documents') return listing;
		});
		const rendered = renderPage();
		await fireEvent.click(checkbox('report.pdf'));
		expect(checkbox('all documents')).toBeChecked();
		await rendered.rerender({ params, data: pageData({ listing }) });
		await screen.findByText('notes.pdf');
		expect(checkbox('all documents')).not.toBeChecked();
		expect(checkbox('notes.pdf')).not.toBeChecked();
		expect(screen.queryByText('1 selected')).not.toBeInTheDocument();
	});

	it('keeps only previously selected IDs across a changed multi-window catalog', async () => {
		const ids = Array.from({ length: 300 }, (_, i) => `catalog-${i}`);
		let matches = ids;
		mockIPC((cmd) => {
			if (cmd === 'get_matching_document_ids') return matches;
		});
		const documents = ids
			.slice(0, 80)
			.map((id) => summary({ id, name: `${id}.pdf` }));
		const rendered = renderPage({ documents, total: 300 });
		await fireEvent.click(checkbox('all documents'));
		expect(await screen.findByText('300 selected')).toBeVisible();
		matches = [...ids.slice(0, -1), 'replacement'];
		await rendered.rerender({
			params,
			data: pageData({ listing: documentWindow(documents, 300, 0, 'v2') }),
		});
		expect(await screen.findByText('299 selected')).toBeVisible();
		expect(checkbox('all documents')).toBePartiallyChecked();
		expect(checkbox('catalog-0.pdf')).toBeChecked();
	});

	it('reports the original batch outcome after switching views mid-move', async () => {
		const report = Promise.withResolvers<{
			completed: number;
			skipped: number;
			failed: number;
		}>();
		mockIPC((cmd) => {
			if (cmd === 'trash_documents') return report.promise;
		});
		const rendered = renderPage();
		await fireEvent.click(checkbox('report.pdf'));
		await fireEvent.click(
			screen.getByRole('button', { name: 'Move to Trash' }),
		);
		await rendered.rerender({
			params,
			data: pageData({ view: 'trash', documents: [trashed] }),
		});
		expect(screen.getByText('Moving to Trash…')).toBeVisible();
		await act(() => report.resolve({ completed: 0, failed: 1, skipped: 0 }));
		expect(
			await screen.findByText(/0 documents moved to Trash. 1 failed/),
		).toBeVisible();
		expect(
			screen.queryByRole('link', { name: 'View Trash' }),
		).not.toBeInTheDocument();
	});

	it('uses one edited OCR snapshot for the entire batch without saving defaults', async () => {
		const settings: OcrSettings = {
			preferences: {
				engine: 'automatic',
				languages: ['eng'],
				tessdata: 'fast',
				paddle_model: null,
				detect_page_orientation: true,
			},
			tesseract_languages: ['eng', 'deu'],
			paddle_languages: ['eng'],
		};
		const report = Promise.withResolvers<null>();
		const ipc = vi.fn((cmd) => {
			if (cmd === 'get_ocr_settings') return settings;
			if (cmd === 'reextract_documents') return report.promise;
		});
		mockIPC(ipc);
		renderPage({
			documents: [summary(), summary({ id: 'doc2', name: 'archived.pdf' })],
		});
		await fireEvent.click(checkbox('report.pdf'));
		await fireEvent.click(checkbox('archived.pdf'));
		await fireEvent.click(screen.getByRole('button', { name: 'Re-extract…' }));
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
		const orientation = dialog.getByLabelText('Detect page orientation');
		expect(orientation).toBeChecked();
		await fireEvent.click(orientation);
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
				detect_page_orientation: false,
			},
		});
		expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
		expect(invalidate).not.toHaveBeenCalled();
		report.resolve(null);
		await waitFor(() =>
			expect(invalidate).toHaveBeenCalledWith(
				dataKeys.collection('col1'),
				true,
			),
		);
		expect(goto).not.toHaveBeenCalled();
	});
});
