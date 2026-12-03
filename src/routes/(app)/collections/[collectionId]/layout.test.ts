import { describe, it, expect, vi } from 'vitest';
import { act, render, screen } from '@testing-library/svelte';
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
	it('reads scoped progress and ignores a late snapshot superseded by an event', async () => {
		const progress = importing(collection.id);
		const depends = vi.fn();
		mockIPC((cmd) => {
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
		listing_revision: 0,
		active: true,
		import: {
			id: 8,
			total: 1000,
			done: 0,
			active: true,
			failed_to_import: 0,
			failed_to_index: 0,
			reading: null,
		},
	};
}

type WorkspaceData = Pick<LayoutProps['data'], 'collection' | 'progress'>;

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

function finished(
	progress: ReturnType<typeof importing>,
): ReturnType<typeof importing> {
	return {
		...progress,
		revision: 2,
		active: false,
		import: { ...progress.import, done: progress.import.total, active: false },
	};
}

describe('Shared collection import activity', () => {
	it('announces import milestones and briefly shows clean completion', async ({
		onTestFinished,
	}) => {
		vi.useFakeTimers();
		onTestFinished(() => {
			vi.useRealTimers();
		});
		const current = { ...collection, id: 'clean' };
		const progress = importing(current.id);
		const workspace = renderWorkspace('documents', {
			collection: current,
			progress,
		});

		const status = screen.getByRole('status');
		expect(status).toHaveTextContent(/^Importing files\.$/);

		await workspace.rerender({
			data: workspaceData({
				collection: current,
				progress: finished(progress),
			}),
		});
		expect(status).toHaveTextContent('Import complete.');
		expect(status).toBeVisible();

		await act(() => {
			vi.advanceTimersByTime(4_000);
		});
		expect(status).toHaveTextContent(/^$/);
	});

	it('summarizes import and indexing failures on Research', () => {
		const current = { ...collection, id: 'failures' };
		const progress = finished(importing(current.id));
		progress.import.failed_to_import = 1;
		progress.import.failed_to_index = 2;

		renderWorkspace('research', { collection: current, progress });

		expect(screen.getByRole('status')).toHaveTextContent(
			'Import finished with errors.',
		);
		const summary = screen.getByText(/1 file couldn’t be imported/);
		expect(summary).toHaveTextContent(
			'2 files were imported but couldn’t be indexed for search',
		);
		expect(screen.queryByRole('progressbar')).not.toBeInTheDocument();
	});
});
