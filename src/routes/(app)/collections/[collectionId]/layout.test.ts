import { describe, it, expect, vi } from 'vitest';
import {
	act,
	render,
	screen,
	fireEvent,
	waitFor,
} from '@testing-library/svelte';
import { mockIPC } from '@tauri-apps/api/mocks';
import { createRawSnippet } from 'svelte';
import { page } from '$app/state';
import Layout from './+layout.svelte';
import { load } from './+layout';
import type {
	Collection,
	ImportProgress,
	PipelineProgress,
} from '#lib/types/documents.js';
import type { LayoutProps } from './$types';

type EventListener = (event: { payload: unknown }) => void;
const listeners = new Map<string, EventListener>();

vi.mock('@tauri-apps/api/event', () => ({
	listen: vi.fn(async (name: string, cb: EventListener) => {
		await Promise.resolve();
		listeners.set(name, cb);
		return () => listeners.delete(name);
	}),
}));

function emitProgress(payload: PipelineProgress) {
	listeners.get('pipeline-progress')!({ payload });
}

const collection: Collection = {
	id: 'col1',
	name: 'Climate Research',
	document_count: 2,
};

describe('Collection workspace shell', () => {
	it.each([
		['/(app)/collections/[collectionId]/research', 'Research'],
		['/(app)/collections/[collectionId]/documents', 'Documents'],
		['/(app)/collections/[collectionId]/documents/[documentId]', 'Documents'],
		['/(app)/collections/[collectionId]/settings', 'Settings'],
	] as const)('renders one persistent shell for %s', (routeId, activeLabel) => {
		page.route.id = routeId;
		const children = createRawSnippet(() => ({
			render: () => '<p>Route content</p>',
		}));

		render(Layout, {
			props: {
				data: {
					provider: null,
					providerError: null,
					progress: undefined,
					searchReady: true,
					collections: [collection],
					collection,
				},
				children,
				params: { collectionId: collection.id },
			},
		});

		expect(screen.getAllByRole('banner')).toHaveLength(1);
		expect(
			screen.getByRole('heading', { level: 1, name: 'Climate Research' }),
		).toBeInTheDocument();
		expect(screen.getByText('Route content')).toBeInTheDocument();
		expect(screen.getByRole('link', { name: activeLabel })).toHaveAttribute(
			'aria-current',
			'page',
		);
	});
});

describe('Pending collection workspace shell', () => {
	it('names the collection after its id until metadata arrives', () => {
		page.route.id = '/(app)/collections/[collectionId]/documents';
		const pending = { ...collection, name: null, document_count: 0 };
		const children = createRawSnippet(() => ({
			render: () => '<p>Route content</p>',
		}));

		render(Layout, {
			props: {
				data: {
					provider: null,
					providerError: null,
					progress: undefined,
					searchReady: false,
					collections: [pending],
					collection: pending,
				},
				children,
				params: { collectionId: pending.id },
			},
		});

		expect(
			screen.getByRole('heading', {
				level: 1,
				name: 'Shared collection col1',
			}),
		).toBeInTheDocument();
	});
});

describe('Collection workspace load', () => {
	it('reads scoped search readiness and ignores a late progress seed superseded by an event', async () => {
		const progress = importing(collection.id);
		const depends = vi.fn();
		mockIPC((cmd, args) => {
			if (cmd === 'get_collection_search_readiness') {
				expect(args).toEqual({ collectionId: collection.id });
				return true;
			}
			if (cmd === 'get_pipeline_progress') {
				emitProgress({
					...progress,
					revision: 3,
					import: { ...progress.import, done: 421 },
				});
				return [importing('other'), progress];
			}
		});

		const data = await loadWorkspace(collection, depends);
		renderWorkspace('research', data);

		expect(depends).toHaveBeenCalledWith('app:collection:col1');
		expect(data.collection).toEqual(collection);
		expect(data.progress).toEqual(progress);
		expect(data.searchReady).toBe(true);
		expect(data).not.toHaveProperty('documents');
		const bar = await screen.findByRole('progressbar', {
			name: 'Files finished',
		});
		expect(bar).toHaveAttribute('value', '421');
		expect(bar).toHaveAttribute('max', '1000');
	});
});

function importing(
	collectionId: string,
): PipelineProgress & { import: ImportProgress } {
	return {
		collection_id: collectionId,
		revision: 1,
		active: true,
		import: {
			id: 8,
			total: 1000,
			done: 0,
			active: true,
			searchable: false,
			failed_to_import: 0,
			failed_to_index: 0,
			reading: null,
		},
	};
}

type WorkspaceData = Pick<
	LayoutProps['data'],
	'collection' | 'progress' | 'searchReady'
>;

async function loadWorkspace(collection: Collection, depends = vi.fn()) {
	return (await load({
		params: { collectionId: collection.id },
		depends,
		parent: async () => ({ collections: [collection] }),
	} as unknown as Parameters<typeof load>[0])) as WorkspaceData;
}

function workspaceData(data: WorkspaceData): LayoutProps['data'] {
	return {
		provider: null,
		providerError: null,
		collections: [data.collection],
		...data,
	};
}

function renderWorkspace(
	section: 'research' | 'documents',
	data: WorkspaceData,
) {
	page.route.id = `/(app)/collections/[collectionId]/${section}`;
	return render(Layout, {
		props: {
			data: workspaceData(data),
			children: createRawSnippet(() => ({
				render: () => '<p>Route content</p>',
			})),
			params: { collectionId: data.collection.id },
		},
	});
}

describe('Shared collection import activity', () => {
	it('announces first search only with both the milestone and current readiness, without announcing file or page ticks', async () => {
		const current = { ...collection, id: 'bulk' };
		const progress = importing(current.id);
		let searchReady = false;
		mockIPC((cmd) => {
			if (cmd === 'get_collection_search_readiness') return searchReady;
			if (cmd === 'get_pipeline_progress') return [progress];
		});
		const { rerender } = renderWorkspace(
			'documents',
			await loadWorkspace(current),
		);
		await screen.findByText('Importing files · 0 of 1,000');
		expect(screen.getByRole('status')).toHaveTextContent('Importing files.');
		expect(screen.queryByText(/Reading/)).not.toBeInTheDocument();

		emitProgress({
			...progress,
			revision: 2,
			import: {
				...progress.import,
				total: 1005,
				done: 421,
				reading: { name: 'scan.pdf', pages_read: 38 },
				searchable: true,
			},
		});
		expect(
			await screen.findByText('Importing files · 421 of 1,005'),
		).toBeVisible();
		const bars = screen.getAllByRole('progressbar');
		expect(bars).toHaveLength(1);
		expect(bars[0]).toBeInstanceOf(HTMLProgressElement);
		expect(bars[0]).toHaveAttribute('value', '421');
		expect(bars[0]).toHaveAttribute('max', '1005');
		expect(screen.getByText('Reading scan.pdf · 38 pages read')).toBeVisible();
		// The event arrived but the collection refresh hasn't supplied readiness yet.
		expect(screen.getByRole('status')).toHaveTextContent(/^Importing files\.$/);
		expect(
			screen.queryByText('You can start searching now.'),
		).not.toBeInTheDocument();

		searchReady = true;
		await rerender({ data: workspaceData(await loadWorkspace(current)) });
		const status = screen.getByRole('status');
		expect(status).toHaveTextContent(/^You can start searching now\.$/);
		expect(status).not.toHaveClass('sr-only');

		// Trashing the only result changes the read, not the sticky progress bit.
		searchReady = false;
		await rerender({
			data: workspaceData(
				await loadWorkspace({ ...current, document_count: 0 }),
			),
		});
		expect(status).not.toHaveTextContent('You can start searching now.');
	});

	it('shows clean completion briefly even if background pipeline work continues', async () => {
		vi.useFakeTimers();
		try {
			const current = { ...collection, id: 'complete' };
			const progress = importing(current.id);
			mockIPC((cmd) => {
				if (cmd === 'get_collection_search_readiness') return true;
				if (cmd === 'get_pipeline_progress') return [progress];
			});
			renderWorkspace('research', await loadWorkspace(current));
			expect(screen.getByRole('progressbar')).toBeVisible();
			expect(screen.getByRole('status')).toHaveTextContent(
				/^Importing files\.$/,
			);

			await act(() =>
				emitProgress({
					...progress,
					revision: 2,
					import: {
						...progress.import,
						active: false,
						searchable: true,
						done: 1000,
					},
				}),
			);
			expect(screen.getByRole('status')).toHaveTextContent('Import complete.');
			expect(screen.queryByRole('progressbar')).not.toBeInTheDocument();

			await act(() => vi.advanceTimersByTime(10_000));
			expect(screen.queryByText('Import complete.')).not.toBeInTheDocument();
		} finally {
			vi.useRealTimers();
		}
	});

	it('loads distinct import and index failures on expansion, including after leaving and returning to the workspace', async () => {
		const current = { ...collection, id: 'failures' };
		const progress = importing(current.id);
		const active = {
			...progress,
			import: { ...progress.import, done: 1, failed_to_import: 1 },
		};
		const terminal = {
			...progress,
			revision: 3,
			active: false,
			import: {
				...progress.import,
				done: 1000,
				active: false,
				failed_to_import: 1,
				failed_to_index: 2,
			},
		};
		let snapshot = active;
		const failuresRead = vi.fn();
		mockIPC((cmd, args) => {
			if (cmd === 'get_collection_search_readiness') return false;
			if (cmd === 'get_pipeline_progress') return [snapshot];
			if (cmd === 'get_import_failures') {
				failuresRead(args);
				return [
					{ path: '/tmp/bad.pdf', kind: 'import', message: 'invalid PDF' },
					...(snapshot.active
						? []
						: [
								{
									path: '/tmp/report.pdf',
									kind: 'index',
									message: 'writer unavailable',
								},
								{
									path: '/tmp/other.pdf',
									kind: 'index',
									message: 'writer unavailable',
								},
							]),
				];
			}
		});

		const documents = renderWorkspace(
			'documents',
			await loadWorkspace(current),
		);
		const warning = await screen.findByText('1 file couldn’t be imported');
		expect(failuresRead).not.toHaveBeenCalled();
		await fireEvent.click(warning);
		expect(
			await screen.findByText('Import failed — /tmp/bad.pdf: invalid PDF'),
		).toBeVisible();
		expect(failuresRead).toHaveBeenLastCalledWith({
			collectionId: 'failures',
			importId: 8,
		});

		documents.unmount();
		// No terminal event reached the UI while away: the layout load reconciles it.
		snapshot = terminal;
		renderWorkspace('research', await loadWorkspace(current));
		const summary = await screen.findByText(
			/2 files were imported but couldn’t be indexed for search/,
		);
		expect(summary).toHaveTextContent('1 file couldn’t be imported');
		expect(screen.queryByRole('progressbar')).not.toBeInTheDocument();
		expect(failuresRead).toHaveBeenCalledTimes(1);
		await fireEvent.click(summary);
		expect(
			await screen.findByText(
				'Indexing failed — /tmp/report.pdf: writer unavailable',
			),
		).toBeVisible();
		expect(failuresRead).toHaveBeenCalledTimes(2);
		// A delayed active event cannot resurrect the finished import.
		await act(() => emitProgress({ ...active, revision: 2 }));
		await waitFor(() =>
			expect(screen.queryByRole('progressbar')).not.toBeInTheDocument(),
		);
	});
});
