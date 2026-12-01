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
import { startInvalidationListeners } from '#lib/invalidation.js';
import {
	seedPipelineProgress,
	pipelineProgressFor,
} from '#lib/pipeline.svelte.js';
import Page from './+page.svelte';
import { load } from './+page';
import type { PageProps } from './$types';
import type {
	Collection,
	DocumentSummary,
	ImportCapabilities,
	PipelineProgress,
} from '#lib/types/documents.js';

type EventListener = (event: { payload: unknown }) => void;
const listeners = new Map<string, EventListener>();

vi.mock('@tauri-apps/api/event', () => ({
	listen: vi.fn(async (name: string, cb: EventListener) => {
		listeners.set(name, cb);
		return () => listeners.delete(name);
	}),
}));

vi.mock('@tauri-apps/plugin-dialog', () => ({
	open: vi.fn(),
}));

function emit(name: string, payload: unknown) {
	listeners.get(name)?.({ payload });
}

const collection: Collection = {
	id: 'col1',
	name: 'Climate Research',
	document_count: 1,
	total_units: 12,
};

const providerStatus = { family: null, model: null, error: null };

const capabilities: ImportCapabilities = {
	extensions: ['pdf', 'docx', 'png', 'jpg'],
	max_original_bytes: 512 * 1024 * 1024,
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
			units: { kind: 'page', total: 12 },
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
	status: { status: 'pending' },
});

const activeProgress: PipelineProgress = {
	collection_id: 'col1',
	store: { pending: 0, active: 0, completed: 1, failed: 0 },
	extract: { pending: 1, active: 1, completed: 0, failed: 0 },
	index: { pending: 0, active: 0, completed: 0, failed: 0 },
};

const idleProgress: PipelineProgress = {
	collection_id: 'col1',
	store: { pending: 0, active: 0, completed: 1, failed: 0 },
	extract: { pending: 0, active: 0, completed: 2, failed: 0 },
	index: { pending: 0, active: 0, completed: 2, failed: 0 },
};

beforeEach(() => {
	listeners.clear();
	vi.mocked(open).mockReset();
	seedPipelineProgress('col1', undefined);
	mockIPC((cmd) => {
		if (cmd === 'get_pipeline_progress') return [];
	});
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
		view: 'active',
		page: 1,
		pageSize: 25,
		total: documents.length,
		documents,
		capabilities,
		progress: undefined,
		...overrides,
	};
}

function renderPage(overrides: Partial<PageProps['data']> = {}) {
	const data = pageData(overrides);
	seedPipelineProgress(data.collection.id, data.progress);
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

describe('Collection documents load', () => {
	it('registers its dependency and reads one bounded active page', async () => {
		const invoked: Array<{ cmd: string; args: Record<string, unknown> }> = [];
		mockIPC((cmd, args) => {
			invoked.push({ cmd, args: (args ?? {}) as Record<string, unknown> });
			if (cmd === 'get_documents') return { total: 1, documents: [summary()] };
			if (cmd === 'get_import_capabilities') return capabilities;
			if (cmd === 'get_pipeline_progress') return [activeProgress];
		});

		const data = await loadPage();

		expect(invoked.map((call) => call.cmd)).toEqual(
			expect.arrayContaining([
				'get_documents',
				'get_import_capabilities',
				'get_pipeline_progress',
			]),
		);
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
			progress: activeProgress,
		});
		expect(pipelineProgressFor('col1')).toEqual(activeProgress);
	});

	it('reads a later all-documents page with a bounded offset', async () => {
		const invoked: Array<{ cmd: string; args: Record<string, unknown> }> = [];
		mockIPC((cmd, args) => {
			invoked.push({ cmd, args: (args ?? {}) as Record<string, unknown> });
			if (cmd === 'get_documents') return { total: 60, documents: [trashed] };
			if (cmd === 'get_import_capabilities') return capabilities;
			if (cmd === 'get_pipeline_progress') return [];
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
			progress: undefined,
		});
	});

	it('falls back to the first page when a page would overflow its offset', async () => {
		const invoked: Array<{ cmd: string; args: Record<string, unknown> }> = [];
		mockIPC((cmd, args) => {
			invoked.push({ cmd, args: (args ?? {}) as Record<string, unknown> });
			if (cmd === 'get_documents') return { total: 0, documents: [] };
			if (cmd === 'get_import_capabilities') return capabilities;
			if (cmd === 'get_pipeline_progress') return [];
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
			if (cmd === 'get_pipeline_progress') return [];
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
			screen.getByRole('button', { name: 'Import documents' }),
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
			screen.queryByRole('button', { name: 'Import documents' }),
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
			screen.getByRole('button', { name: 'Import documents' }),
		).toBeInTheDocument();
		expect(
			screen.queryByText('Waiting for collection data'),
		).not.toBeInTheDocument();
	});

	it('shows a ready document with its unit kind and a labeled trash action', () => {
		renderPage();

		const link = screen.getByRole('link', { name: /report\.pdf/ });
		expect(link).toHaveAttribute('href', '/collections/col1/documents/doc1');
		expect(screen.getByText('12 pages')).toBeInTheDocument();
		expect(
			screen.getByRole('button', { name: 'Trash document' }),
		).toBeInTheDocument();
		expect(
			screen.queryByText('Partial search coverage'),
		).not.toBeInTheDocument();
	});

	it.each([
		['page', 12, '12 pages'],
		['slide', 3, '3 slides'],
		['sheet', 2, '2 sheets'],
	] as const)('labels ready %s units', (kind, total, expected) => {
		renderPage({
			documents: [
				summary({
					status: {
						status: 'ready',
						mime: 'application/pdf',
						units: { kind, total },
					},
				}),
			],
			total: 1,
		});

		expect(screen.getByText(expected)).toBeInTheDocument();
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

	it('renders pending extraction with a process action', async () => {
		const invoked: unknown[] = [];
		mockIPC((cmd, args) => {
			if (cmd === 'process_pending') {
				invoked.push(args);
				return null;
			}
		});

		renderPage({
			documents: [summary({ status: { status: 'pending' } })],
			total: 1,
		});

		expect(screen.getByText('Pending extraction')).toBeInTheDocument();
		await fireEvent.click(screen.getByRole('button', { name: 'Process' }));

		await waitFor(() =>
			expect(invalidate).toHaveBeenCalledWith('app:collection:col1'),
		);
		expect(invoked).toEqual([{ collectionId: 'col1', documentId: 'doc1' }]);
	});

	it('renders a failed extraction with its reason, retry action and a partial index badge', async () => {
		mockIPC((cmd) => {
			if (cmd === 'retry_extraction') return null;
		});

		renderPage({
			documents: [
				summary({
					status: {
						status: 'failed',
						kind: 'corrupt',
						message: 'not a readable document',
					},
					partially_indexed: true,
				}),
			],
			total: 1,
		});

		expect(
			screen.getByText(
				'Extraction failed (unreadable file): not a readable document',
			),
		).toBeInTheDocument();
		expect(screen.getByText('Partial search coverage')).toBeInTheDocument();

		await fireEvent.click(
			screen.getByRole('button', { name: 'Retry extraction' }),
		);
		await waitFor(() =>
			expect(invalidate).toHaveBeenCalledWith('app:collection:col1'),
		);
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

	it('uses the capabilities’ actual extensions and shows the input size bound', async () => {
		vi.mocked(open).mockResolvedValue(null);

		renderPage();
		expect(screen.getByText('Up to 512 MB per file')).toBeInTheDocument();

		await fireEvent.click(
			screen.getByRole('button', { name: 'Import documents' }),
		);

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

	it('reports accepted, duplicate and failed import outcomes without merging entities', async () => {
		const report = {
			accepted: [
				{
					path: '/tmp/new.pdf',
					document_id: 'doc3',
					duplicate: false,
					name: 'new.pdf',
					summary: summary({ id: 'doc3', name: 'new.pdf' }),
				},
				{
					path: '/tmp/report.pdf',
					document_id: 'doc1',
					duplicate: true,
					name: 'report.pdf',
					summary: summary(),
				},
			],
			failed: [{ path: '/tmp/bad.xyz', message: 'unsupported input' }],
		};
		vi.mocked(open).mockResolvedValue([
			'/tmp/new.pdf',
			'/tmp/report.pdf',
			'/tmp/bad.xyz',
		]);
		mockIPC((cmd) => {
			if (cmd === 'start_import') return report;
		});

		renderPage();
		await fireEvent.click(
			screen.getByRole('button', { name: 'Import documents' }),
		);

		expect(await screen.findByText('2 files accepted.')).toBeInTheDocument();
		const accepted = screen
			.getByText('2 files accepted.')
			.closest('[role="status"]') as HTMLElement;
		expect(within(accepted).getByText('new.pdf')).toBeInTheDocument();
		expect(
			within(accepted).getByText(/already in this collection/),
		).toBeInTheDocument();
		expect(
			within(accepted).getByText(/its existing name is unchanged/),
		).toBeInTheDocument();
		expect(
			screen.getByText('/tmp/bad.xyz: unsupported input'),
		).toBeInTheDocument();
		expect(
			screen.queryByRole('link', { name: /new\.pdf/ }),
		).not.toBeInTheDocument();
		expect(invalidate).toHaveBeenCalledWith('app:collections');
		expect(invalidate).toHaveBeenCalledWith('app:collection:col1');
	});

	it('shows why an import could not be started', async () => {
		vi.mocked(open).mockResolvedValue(['/tmp/report.pdf']);
		mockIPC((cmd) => {
			if (cmd === 'start_import') throw new Error('disk full');
		});

		renderPage();
		await fireEvent.click(
			screen.getByRole('button', { name: 'Import documents' }),
		);

		expect(await screen.findByText('disk full')).toBeInTheDocument();
	});

	it('shows why a document action failed', async () => {
		mockIPC((cmd) => {
			if (cmd === 'retry_extraction') throw new Error('importer unavailable');
		});

		renderPage({
			documents: [
				summary({
					status: {
						status: 'failed',
						kind: 'extractor',
						message: 'failed',
					},
				}),
			],
			total: 1,
		});

		await fireEvent.click(
			screen.getByRole('button', { name: 'Retry extraction' }),
		);

		expect(await screen.findByText('importer unavailable')).toBeInTheDocument();
	});

	it('shows the route’s initial pipeline progress', async () => {
		renderPage({
			documents: [],
			total: 0,
			collection: { ...collection, document_count: 0 },
			progress: activeProgress,
		});

		expect(
			await screen.findByText('Processing documents…'),
		).toBeInTheDocument();
		expect(screen.getByText('Extract')).toBeInTheDocument();
		expect(screen.getByText('0/2')).toBeInTheDocument();
	});

	it('updates pipeline display from the app-wide listener and re-reads when it goes idle', async () => {
		await startInvalidationListeners();

		renderPage({
			documents: [],
			total: 0,
			collection: { ...collection, document_count: 0 },
			progress: undefined,
		});

		emit('pipeline-progress', activeProgress);
		expect(
			await screen.findByText('Processing documents…'),
		).toBeInTheDocument();
		expect(screen.getByText('Extract')).toBeInTheDocument();
		expect(invalidate).not.toHaveBeenCalled();

		emit('pipeline-progress', idleProgress);
		expect(await screen.findByText('No documents yet')).toBeInTheDocument();
		expect(screen.queryByText('Extract')).not.toBeInTheDocument();
		expect(invalidate).toHaveBeenCalledWith('app:collections');
		expect(invalidate).toHaveBeenCalledWith('app:collection:col1');
	});

	it('does not let a late route read replace newer listener progress', async () => {
		await startInvalidationListeners();
		const reads: Array<(progress: unknown) => void> = [];
		mockIPC((cmd) => {
			if (cmd === 'get_documents') return { total: 0, documents: [] };
			if (cmd === 'get_import_capabilities') return capabilities;
			if (cmd === 'get_pipeline_progress') {
				return new Promise((resolve) => reads.push(resolve));
			}
		});
		seedPipelineProgress('col1', undefined);

		const loading = loadPage();
		// The pipeline starts while the route's own progress read is in flight.
		emit('pipeline-progress', activeProgress);
		reads[0]([]);
		const loaded = (await loading) as Partial<PageProps['data']>;

		render(Page, {
			props: {
				params: { collectionId: 'col1' },
				data: pageData(loaded),
			},
		});

		expect(pipelineProgressFor('col1')).toEqual(activeProgress);
		expect(screen.getByText('Processing documents…')).toBeVisible();
	});

	it('does not revive progress an idle snapshot already ended', async () => {
		await startInvalidationListeners();
		const reads: Array<(progress: unknown) => void> = [];
		mockIPC((cmd) => {
			if (cmd === 'get_documents') return { total: 0, documents: [] };
			if (cmd === 'get_import_capabilities') return capabilities;
			if (cmd === 'get_pipeline_progress') {
				return new Promise((resolve) => reads.push(resolve));
			}
		});
		seedPipelineProgress('col1', undefined);

		const loading = loadPage();
		// The pipeline goes idle while the route's read is still in flight, and
		// that read then returns the snapshot from before it finished.
		emit('pipeline-progress', idleProgress);
		reads[0]([activeProgress]);
		const loaded = (await loading) as Partial<PageProps['data']>;

		render(Page, {
			props: {
				params: { collectionId: 'col1' },
				data: pageData(loaded),
			},
		});

		expect(pipelineProgressFor('col1')).toBeUndefined();
		expect(screen.queryByText('Processing documents…')).not.toBeInTheDocument();
	});

	it('does not register a pipeline listener of its own', () => {
		renderPage();

		expect(listeners.size).toBe(0);
	});
});
