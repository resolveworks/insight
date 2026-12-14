import { searchCoverage } from '../tests/fixtures/pipeline';
import { describe, it, expect, beforeAll, vi } from 'vitest';
import { mockIPC } from '@tauri-apps/api/mocks';
import { trashDocument } from './api/document';
import { invalidate } from '$app/navigation';
import { navigating } from '$app/state';
import {
	flushPipelineRefreshes,
	observePipelineProgress,
	startInvalidationListeners,
} from './invalidation';
import type { PipelineProgress } from './types/documents';

type EventListener = (event: { payload: unknown }) => void;
const listeners = new Map<string, EventListener>();

vi.mock('@tauri-apps/api/event', () => ({
	listen: vi.fn(async (name: string, cb: EventListener) => {
		listeners.set(name, cb);
		return () => listeners.delete(name);
	}),
}));

function emit(name: string, payload: unknown) {
	listeners.get(name)!({ payload });
}

function activeImport(
	collectionId: string,
): PipelineProgress & { import: NonNullable<PipelineProgress['import']> } {
	return {
		collection_id: collectionId,
		revision: 1,
		listing_revision: 0,
		search: searchCoverage(),
		active: true,
		import: {
			id: 1,
			total: 500,
			done: 0,
			active: true,
			failed_to_import: 0,
			reading: null,
		},
	};
}

beforeAll(async () => {
	await startInvalidationListeners();
	await flushPipelineRefreshes();
});

describe('Backend invalidation signals', () => {
	it('re-reads a collection and the collection list after a peer change', () => {
		emit('collection-invalidated', { collection_id: 'col1' });

		expect(invalidate).toHaveBeenCalledWith('app:collections', true);
		expect(invalidate).toHaveBeenCalledWith('app:collection:col1', true);
	});

	it('refreshes the filename listing after commits, not on import completion while indexing is outstanding', async () => {
		const progress = activeImport('col2');
		observePipelineProgress(progress);
		expect(invalidate).toHaveBeenCalledExactlyOnceWith(
			'app:import-failures:col2',
			true,
		);
		vi.mocked(invalidate).mockClear();
		const finishedImport = {
			...progress,
			revision: 2,
			import: {
				...progress.import,
				done: progress.import.total,
				active: false,
			},
		};
		emit('pipeline-progress', finishedImport);
		expect(invalidate).not.toHaveBeenCalled();

		const committed = { ...finishedImport, revision: 3, listing_revision: 3 };
		emit('pipeline-progress', committed);
		observePipelineProgress(committed);
		await vi.waitFor(() =>
			expect(invalidate).toHaveBeenCalledExactlyOnceWith(
				'app:listing:col2',
				true,
			),
		);
	});

	it('refreshes only the failure details when a file fails or a new import clears the list', async () => {
		const progress = activeImport('col-failures');
		const failed = { ...progress.import, done: 1, failed_to_import: 1 };
		const updates = [progress.import, failed, { ...progress.import, id: 2 }];
		for (const [index, activity] of updates.entries()) {
			emit('pipeline-progress', {
				...progress,
				revision: index + 1,
				import: activity,
			});
			await vi.waitFor(() =>
				expect(invalidate).toHaveBeenCalledExactlyOnceWith(
					'app:import-failures:col-failures',
					true,
				),
			);
			vi.mocked(invalidate).mockClear();
		}
	});

	it('refreshes a new period with the same failure count alongside an index commit', async () => {
		const progress = activeImport('col-replaced');
		const failed = { ...progress.import, done: 1, failed_to_import: 1 };
		observePipelineProgress({ ...progress, import: failed });
		vi.mocked(invalidate).mockClear();

		// The snapshot that cleared the list was superseded before it reached us.
		emit('pipeline-progress', {
			...progress,
			revision: 3,
			listing_revision: 3,
			import: { ...failed, id: 2 },
		});
		await vi.waitFor(() => expect(invalidate).toHaveBeenCalledTimes(2));
		expect(invalidate).toHaveBeenCalledWith('app:listing:col-replaced', true);
		expect(invalidate).toHaveBeenCalledWith(
			'app:import-failures:col-replaced',
			true,
		);
	});

	it('coalesces sync commits during a listing read, then refreshes counts on idle', async () => {
		const progress = { ...activeImport('col-sync'), import: null };
		let releaseRead!: () => void;
		vi.mocked(invalidate).mockImplementationOnce(
			() => new Promise<void>((resolve) => (releaseRead = resolve)),
		);
		emit('pipeline-progress', progress);
		for (const revision of [2, 3, 4]) {
			emit('pipeline-progress', {
				...progress,
				revision,
				listing_revision: revision,
			});
		}
		expect(invalidate).toHaveBeenCalledExactlyOnceWith(
			'app:listing:col-sync',
			true,
		);
		releaseRead();
		await vi.waitFor(() => expect(invalidate).toHaveBeenCalledTimes(2));
		expect(invalidate).toHaveBeenNthCalledWith(2, 'app:listing:col-sync', true);

		emit('pipeline-progress', {
			...progress,
			revision: 5,
			listing_revision: 4,
			active: false,
		});
		await vi.waitFor(() => expect(invalidate).toHaveBeenCalledTimes(4));
		expect(invalidate).toHaveBeenCalledWith('app:collections', true);
		expect(invalidate).toHaveBeenCalledWith('app:collection:col-sync', true);
	});

	it('refreshes collection counts once filename coverage is complete even if text is still updating', () => {
		const progress = {
			...activeImport('col-checking'),
			import: null,
			search: searchCoverage({ catalog: 'checking', evidence: 'updating' }),
		};
		emit('pipeline-progress', progress);
		expect(invalidate).not.toHaveBeenCalled();
		emit('pipeline-progress', {
			...progress,
			revision: 2,
			search: searchCoverage({ evidence: 'updating' }),
		});
		expect(invalidate).toHaveBeenCalledWith('app:collections', true);
		expect(invalidate).toHaveBeenCalledWith(
			'app:collection:col-checking',
			true,
		);
	});

	it('waits for navigation to commit before refreshing failures and counts, and ignores stale events', async () => {
		const progress = activeImport('col4');
		emit('pipeline-progress', { ...progress, revision: 2, import: null });
		const idleWithFailure = {
			...progress,
			active: false,
			import: {
				...progress.import,
				total: 1,
				done: 1,
				failed_to_import: 1,
				active: false,
			},
		};
		emit('pipeline-progress', idleWithFailure);
		expect(invalidate).not.toHaveBeenCalled();

		const navigation = Promise.withResolvers<void>();
		navigating.complete = navigation.promise;
		emit('pipeline-progress', { ...idleWithFailure, revision: 3 });
		expect(invalidate).not.toHaveBeenCalled();
		navigating.complete = null;
		navigation.resolve();
		await vi.waitFor(() => expect(invalidate).toHaveBeenCalledTimes(3));
		expect(invalidate).toHaveBeenCalledWith('app:collections', true);
		expect(invalidate).toHaveBeenCalledWith('app:collection:col4', true);
		expect(invalidate).toHaveBeenCalledWith('app:import-failures:col4', true);
	});

	it('refreshes peer changes on the destination instead of the departing page', async () => {
		const navigation = Promise.withResolvers<void>();
		navigating.complete = navigation.promise;
		emit('collection-invalidated', { collection_id: 'col5' });
		expect(invalidate).not.toHaveBeenCalled();
		navigating.complete = null;
		navigation.resolve();
		await vi.waitFor(() =>
			expect(invalidate).toHaveBeenCalledWith('app:collection:col5', true),
		);
		expect(invalidate).toHaveBeenCalledWith('app:collections', true);
	});

	it('waits for the final filename navigation after a local change', async () => {
		const first = Promise.withResolvers<void>();
		const second = Promise.withResolvers<void>();
		navigating.complete = first.promise;
		mockIPC(() => null);
		const changed = trashDocument('col6', 'doc1');
		await new Promise((resolve) => setTimeout(resolve, 0));
		expect(invalidate).not.toHaveBeenCalled();
		navigating.complete = second.promise;
		first.reject(new Error('navigation aborted'));
		await new Promise((resolve) => setTimeout(resolve, 0));
		expect(invalidate).not.toHaveBeenCalled();
		navigating.complete = null;
		second.resolve();
		await changed;
		expect(invalidate).toHaveBeenCalledWith('app:collection:col6', true);
		expect(invalidate).toHaveBeenCalledWith('app:collections', true);
	});

	it.each(['col1', null])(
		're-reads sharing status for sharing change %s',
		(namespace) => {
			emit('sharing-status-changed', { namespace });

			expect(invalidate).toHaveBeenCalledWith('app:sharing', true);
		},
	);
});
