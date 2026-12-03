import { describe, it, expect, beforeAll, vi } from 'vitest';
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
		active: true,
		import: {
			id: 1,
			total: 500,
			done: 0,
			active: true,
			failed_to_import: 0,
			failed_to_index: 0,
			reading: null,
		},
	};
}

beforeAll(async () => {
	await startInvalidationListeners();
	flushPipelineRefreshes();
});

describe('Backend invalidation signals', () => {
	it('re-reads a collection and the collection list after a peer change', () => {
		emit('collection-invalidated', { collection_id: 'col1' });

		expect(invalidate).toHaveBeenCalledWith('app:collections');
		expect(invalidate).toHaveBeenCalledWith('app:collection:col1');
	});

	it('refreshes Documents when the listing changes, not for progress ticks or duplicate reads', () => {
		const progress = activeImport('col2');
		observePipelineProgress(progress);
		observePipelineProgress({
			...progress,
			revision: 2,
			import: { ...progress.import, done: 1 },
		});
		expect(invalidate).not.toHaveBeenCalled();

		const published = { ...progress, revision: 3, listing_revision: 3 };
		emit('pipeline-progress', published);
		observePipelineProgress(published);
		expect(invalidate).toHaveBeenCalledExactlyOnceWith('app:listing:col2');
	});

	it('waits for navigation to commit before refreshing and ignores stale idle events', () => {
		const progress = {
			collection_id: 'col4',
			listing_revision: 0,
			revision: 2,
			active: true,
			import: null,
		};
		emit('pipeline-progress', progress);
		emit('pipeline-progress', { ...progress, revision: 1, active: false });
		expect(invalidate).not.toHaveBeenCalled();

		navigating.type = 'link';
		emit('pipeline-progress', { ...progress, revision: 3, active: false });
		expect(invalidate).not.toHaveBeenCalled();
		// Kit calls afterNavigate before it clears navigating.type.
		flushPipelineRefreshes();
		navigating.type = null;
		expect(invalidate).toHaveBeenCalledWith('app:collections');
		expect(invalidate).toHaveBeenCalledWith('app:collection:col4');
		expect(invalidate).toHaveBeenCalledTimes(2);
	});

	it.each(['col1', null])(
		're-reads sharing status for sharing change %s',
		(namespace) => {
			emit('sharing-status-changed', { namespace });

			expect(invalidate).toHaveBeenCalledWith('app:sharing');
		},
	);
});
