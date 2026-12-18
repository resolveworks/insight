import { importing, reextracting } from '../../../../tests/fixtures/pipeline';
import { describe, it, expect, vi } from 'vitest';
import { act, render, screen } from '@testing-library/svelte';
import { emit } from '@tauri-apps/api/event';
import { registerListeners } from '#lib/invalidation.js';
import { mockIPC } from '@tauri-apps/api/mocks';
import { createRawSnippet } from 'svelte';
import { page } from '$app/state';
import Layout from './+layout.svelte';
import { load } from './+layout';
import type { Collection } from '#lib/types/files.js';
import type { LayoutProps } from './$types';

const collection: Collection = {
	id: 'col1',
	name: 'Climate Research',
	file_count: 2,
};

describe('Collection workspace shell', () => {
	it('leaves navigation to the file page when reading a file', () => {
		renderWorkspace('files/[fileId]', {
			collection,
			progress: undefined,
		});

		expect(screen.getByText('Route content')).toBeInTheDocument();
		expect(screen.queryByRole('banner')).not.toBeInTheDocument();
		expect(
			screen.queryByRole('navigation', { name: 'Collection sections' }),
		).not.toBeInTheDocument();
	});

	it.each([
		['/(app)/collections/[collectionId]/research', 'Research'],
		['/(app)/collections/[collectionId]/files', 'Files'],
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
					update: Promise.resolve(null),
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
		page.route.id = '/(app)/collections/[collectionId]/files';
		const pending = { ...collection, name: null, file_count: 0 };
		const children = createRawSnippet(() => ({
			render: () => '<p>Route content</p>',
		}));

		render(Layout, {
			props: {
				data: {
					provider: null,
					providerError: null,
					update: Promise.resolve(null),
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
		mockIPC(
			async (cmd) => {
				if (cmd === 'get_pipeline_progress') {
					await emit('pipeline-progress', {
						...progress,
						revision: 3,
						import: { ...progress.import, done: 421 },
					});
					return [importing('other'), progress];
				}
			},
			{ shouldMockEvents: true },
		);
		await registerListeners();

		const data = await loadWorkspace(collection, depends);
		renderWorkspace('research', data);

		expect(depends).toHaveBeenCalledWith('app:collection:col1');
		expect(data.collection).toEqual(collection);
		expect(data.progress).toEqual(progress);
		expect(data).not.toHaveProperty('files');
		const bar = await screen.findByRole('progressbar', {
			name: 'Importing files',
		});
		expect(bar).toHaveAttribute('value', '421');
		expect(bar).toHaveAttribute('max', '1000');
	});
});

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
		update: Promise.resolve(null),
		collections: [data.collection],
		...data,
	};
}

function renderWorkspace(
	section: 'research' | 'files' | 'files/[fileId]',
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

describe('File import activity across collection pages', () => {
	it('announces import completion while background work is still active', async ({
		onTestFinished,
	}) => {
		vi.useFakeTimers();
		onTestFinished(() => {
			vi.useRealTimers();
		});
		const current = { ...collection, id: 'clean' };
		const progress = importing(current.id);
		const workspace = renderWorkspace('files', {
			collection: current,
			progress,
		});

		const status = screen.getByRole('status');
		expect(status).toHaveTextContent(/^Importing files\.$/);
		expect(
			screen.getByText('New files may not appear in search yet.'),
		).toBeVisible();

		await workspace.rerender({
			data: workspaceData({
				collection: current,
				progress: { ...finished(progress), active: true },
			}),
		});
		expect(status).toHaveTextContent('Import complete.');
		expect(
			screen.queryByText('New files may not appear in search yet.'),
		).not.toBeInTheDocument();
		expect(status).toBeVisible();

		await act(() => {
			vi.advanceTimersByTime(4_000);
		});
		expect(status).toHaveTextContent(/^$/);
	});

	it('summarizes import failures on Research', () => {
		const current = { ...collection, id: 'failures' };
		const progress = finished(importing(current.id));
		progress.import.failed = 1;

		renderWorkspace('research', { collection: current, progress });

		expect(screen.getByRole('status')).toHaveTextContent(
			'Import finished with errors.',
		);
		expect(screen.getByText('1 file couldn’t be imported')).toBeVisible();
		expect(screen.queryByRole('progressbar')).not.toBeInTheDocument();
	});
});

it('reports re-extraction separately from a simultaneous import and retains skips and failures', async () => {
	const current = { ...collection, id: 'overlap' };
	const run = reextracting(current.id, 4);
	const progress = {
		...importing(current.id),
		reextraction: {
			...run.reextraction,
			done: 1,
			reading: { name: 'survey.pdf', pages_read: 17 },
		},
	};
	const workspace = renderWorkspace('files', {
		collection: current,
		progress,
	});
	expect(
		screen.getByRole('progressbar', { name: 'Importing files' }),
	).toHaveAttribute('max', '1000');
	const bar = screen.getByRole('progressbar', { name: 'Re-extracting files' });
	expect(bar).toHaveAttribute('value', '1');
	expect(bar).toHaveAttribute('max', '4');
	expect(screen.getByText('Reading survey.pdf · 17 pages read')).toBeVisible();
	await workspace.rerender({
		data: workspaceData({
			collection: current,
			progress: {
				...progress,
				revision: 2,
				reextraction: {
					...run.reextraction,
					done: 4,
					active: false,
					skipped: 1,
					failed: 1,
					first_error: 'Unreadable PDF',
				},
			},
		}),
	});
	expect(screen.getAllByRole('progressbar')).toHaveLength(1);
	expect(
		screen.getByText(/2 completed, 1 skipped, 1 failed. Unreadable PDF/),
	).toBeVisible();
});
